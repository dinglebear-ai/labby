//! Startup files that a shell with Labby's hooks could stumble over.

use super::*;

/// Some systems have hooks of their own, which are not what is tried here.
const NONE: &str = "unset PROMPT_COMMAND PS0\n";

/// How bash-preexec 0.5 and later adds itself: with lines in $PROMPT_COMMAND
/// that put its own hooks there at the first prompt. As in the original, but
/// for what has nothing to do with that.
const PREEXEC: &str = r#"
__bp_install_string=$'__bp_trap_string="$(trap -p DEBUG)"\ntrap - DEBUG\n__bp_install'
__bp_trim_whitespace() {
    local var=${1:?} text=${2:-}
    text="${text#"${text%%[![:space:]]*}"}"
    text="${text%"${text##*[![:space:]]}"}"
    printf -v "$var" '%s' "$text"
}
__bp_sanitize_string() {
    local var=${1:?} text=${2:-} sanitized
    __bp_trim_whitespace sanitized "$text"
    sanitized=${sanitized%;}
    sanitized=${sanitized#;}
    __bp_trim_whitespace sanitized "$sanitized"
    printf -v "$var" '%s' "$sanitized"
}
__bp_interactive_mode() { __bp_preexec_interactive_mode="on"; }
__bp_set_ret_value() { return ${1:+"$1"}; }
__bp_precmd_invoke_cmd() {
    __bp_last_ret_value="$?" BP_PIPESTATUS=("${PIPESTATUS[@]}")
    local precmd_function
    for precmd_function in "${precmd_functions[@]}"; do
        if type -t "$precmd_function" 1>/dev/null; then
            __bp_set_ret_value "$__bp_last_ret_value"
            "$precmd_function"
        fi
    done
    __bp_set_ret_value "$__bp_last_ret_value"
}
__bp_in_prompt_command() {
    local prompt_command_array IFS=$'\n;'
    read -rd '' -a prompt_command_array <<< "${PROMPT_COMMAND[*]:-}"
    local trimmed_arg command trimmed_command
    __bp_trim_whitespace trimmed_arg "${1:-}"
    for command in "${prompt_command_array[@]:-}"; do
        __bp_trim_whitespace trimmed_command "$command"
        if [[ "$trimmed_command" == "$trimmed_arg" ]]; then
            return 0
        fi
    done
    return 1
}
__bp_preexec_invoke_exec() {
    if [[ -z "${__bp_preexec_interactive_mode:-}" ]]; then
        return
    elif [[ 0 -eq "${BASH_SUBSHELL:-}" ]]; then
        __bp_preexec_interactive_mode=""
    fi
    if __bp_in_prompt_command "${BASH_COMMAND:-}"; then
        __bp_preexec_interactive_mode=""
        return
    fi
    local this_command
    this_command=$(HISTTIMEFORMAT='' builtin history 1)
    this_command="${this_command#*[[:digit:]][* ] }"
    local preexec_function
    for preexec_function in "${preexec_functions[@]:-}"; do
        if type -t "$preexec_function" 1>/dev/null; then
            "$preexec_function" "$this_command"
        fi
    done
}
__bp_install() {
    if [[ "${PROMPT_COMMAND[*]:-}" == *"__bp_precmd_invoke_cmd"* ]]; then
        return 1
    fi
    trap '__bp_preexec_invoke_exec "$_"' DEBUG
    local existing_prompt_command
    existing_prompt_command="${PROMPT_COMMAND:-}"
    existing_prompt_command="${existing_prompt_command//$__bp_install_string/:}"
    existing_prompt_command="${existing_prompt_command//$'\n':$'\n'/$'\n'}"
    existing_prompt_command="${existing_prompt_command//$'\n':;/$'\n'}"
    __bp_sanitize_string existing_prompt_command "$existing_prompt_command"
    if [[ "${existing_prompt_command:-:}" == ":" ]]; then
        existing_prompt_command=
    fi
    PROMPT_COMMAND='__bp_precmd_invoke_cmd'
    PROMPT_COMMAND+=${existing_prompt_command:+$'\n'$existing_prompt_command}
    if (( BASH_VERSINFO[0] > 5 || (BASH_VERSINFO[0] == 5 && BASH_VERSINFO[1] >= 1) )); then
        PROMPT_COMMAND+=('__bp_interactive_mode')
    else
        PROMPT_COMMAND+=$'\n__bp_interactive_mode'
    fi
    precmd_functions+=(precmd)
    preexec_functions+=(preexec)
    __bp_precmd_invoke_cmd
    __bp_interactive_mode
}
__bp_install_after_session_init() {
    local sanitized_prompt_command
    __bp_sanitize_string sanitized_prompt_command "${PROMPT_COMMAND:-}"
    if [[ -n "$sanitized_prompt_command" ]]; then
        PROMPT_COMMAND=${sanitized_prompt_command}$'\n'
    fi
    PROMPT_COMMAND+=${__bp_install_string}
}
__bp_install_after_session_init
preexec() { echo "ran:$1"; }
precmd() { last="$?"; }
"#;

#[tokio::test]
async fn bash_preexec_goes_on_with_its_work() {
    for own in ["", "PROMPT_COMMAND='hooks=$((${hooks-0}+1))'\n"] {
        let files = format!("{NONE}{own}{PREEXEC}");
        let Some(mut alice) = Person::new("bash", &[(".bash_profile", &files)]).await else {
            return;
        };
        for word in ["one", "two", "three"] {
            let line = format!("echo {word}");
            let run = alice.run(&line).await;
            assert_eq!(run[0]["commandLine"], line, "{run:?}");
            assert_eq!(printed(&run), format!("ran:{line}\r\n{word}\r\n"));
        }
        let end = alice.run("(exit 3)").await.pop().unwrap();
        assert_eq!(end["exitCode"], 3, "{end}");
        let line = "echo \"$last.${hooks-5}\"";
        assert_eq!(
            printed(&alice.run(line).await),
            format!("ran:{line}\r\n3.5\r\n")
        );
    }
}

/// Read in a shell that has Labby's hooks already.
#[tokio::test]
async fn bash_preexec_can_come_later() {
    for own in ["", "PROMPT_COMMAND=:\n"] {
        let later = format!("{own}{PREEXEC}");
        let files = [
            (".bash_profile", "PROMPT_COMMAND='hooks=1'\n"),
            (".later", &later),
        ];
        let Some(mut alice) = Person::new("bash", &files).await else {
            return;
        };
        alice.run(". ~/.later").await;
        // An empty line is no command for it either, and neither are our hooks.
        alice.client.dispatch(T1, 900, input("\r")).await;
        for word in ["one", "two"] {
            let line = format!("echo {word}");
            let run = alice.run(&line).await;
            assert_eq!(printed(&run), format!("ran:{line}\r\n{word}\r\n"));
        }
        let all = output(&alice.client, T1);
        assert_eq!(all.matches("ran:").count(), 2, "{own:?}: {all}");
    }
}

/// People read their startup files again after a change.
#[tokio::test]
async fn startup_files_can_be_read_again() {
    let hook = "PROMPT_COMMAND='seen=\"$? ${PIPESTATUS[*]}\" hooks=$((${hooks-0}+1))'\n";
    let more = "PROMPT_COMMAND+=('seen=\"$seen $?\"')\n";
    for (own, end) in [(hook, ""), (&format!("{hook}{more}"), " 5")] {
        let first = format!("{NONE}. ~/.bashrc");
        let files = [(".bash_profile", first.as_str()), (".bashrc", own)];
        let Some(mut alice) = Person::new("bash", &files).await else {
            return;
        };
        alice.run("(exit 3) | (exit 4) | (exit 5)").await;
        let run = alice.run("echo \"$hooks: $seen\"").await;
        assert_eq!(printed(&run), format!("2: 5 3 4 5{end}\r\n"));
        // Twice, as the second time the hooks are those put back.
        for hooks in ["4", "6"] {
            let run = alice.run(". ~/.bashrc").await;
            assert_eq!(run.last().unwrap()["exitCode"], 0, "{run:?}");
            assert_eq!(printed(&run), "");
            let run = alice.run("echo $hooks").await;
            assert_eq!(printed(&run), format!("{hooks}\r\n"));
        }
        alice.in_step().await;
    }
}

/// Tools put a hook of theirs before all others, but only Labby's first one knows
/// how a command ended. No hook of the person's is left out or runs twice.
#[tokio::test]
async fn hooks_that_are_put_first_leave_exit_codes_true() {
    let own = format!("{NONE}PROMPT_COMMAND='hooks=$((${{hooks-0}}+1))'\n");
    for more in [
        "PROMPT_COMMAND=('more=$((${more-0}+1))' \"${PROMPT_COMMAND[@]}\")",
        "PROMPT_COMMAND=\"more=\\$((\\${more-0}+1)); $PROMPT_COMMAND\"",
        "PROMPT_COMMAND=(\"$PROMPT_COMMAND\" 'more=$((${more-0}+1))')",
    ] {
        for line in [". ~/.later", more] {
            let files = [(".bash_profile", own.as_str()), (".later", more)];
            let Some(mut alice) = Person::new("bash", &files).await else {
                return;
            };
            alice.run(line).await;
            for hooks in ["2 1", "4 3"] {
                let run = alice.run("echo \"$hooks $more\"").await;
                assert_eq!(printed(&run), format!("{hooks}\r\n"), "{line}: {more}");
                let end = alice.run("(exit 3)").await.pop().unwrap();
                assert_eq!(end["exitCode"], 3, "{line}: {more}: {end}");
            }
            alice.in_step().await;
        }
    }
}

/// A file that was read last time already has its hook once, however often it is
/// read again.
#[tokio::test]
async fn a_hook_that_is_put_first_again_and_again_is_there_once() {
    let files = [
        (".bash_profile", "unset PROMPT_COMMAND PS0\n. ~/.bashrc\n"),
        (
            ".bashrc",
            "PROMPT_COMMAND='hooks=$((${hooks-0}+1))'\nPROMPT_COMMAND=('more=$((${more-0}+1))' \"${PROMPT_COMMAND[@]}\")\n",
        ),
    ];
    let Some(mut alice) = Person::new("bash", &files).await else {
        return;
    };
    for hooks in ["2 2", "4 4", "6 6"] {
        alice.run(". ~/.bashrc").await;
        let run = alice.run("echo \"$hooks $more\"").await;
        assert_eq!(printed(&run), format!("{hooks}\r\n"));
    }
}

/// Without the hooks and `$PS0` nothing is left that could tell of an end.
#[tokio::test]
async fn startup_files_that_clear_all_hooks_leave_no_command_open() {
    let again = format!("{NONE}PROMPT_COMMAND='hooks=$((${{hooks-0}}+1))'\n");
    let files = [
        (".bash_profile", ". ~/.bashrc\n"),
        (".bashrc", again.as_str()),
        (".clears", NONE),
    ];
    let Some(mut alice) = Person::new("bash", &files).await else {
        return;
    };
    for (file, hooks) in [(".bashrc", "2"), (".clears", "3")] {
        let end = alice.run(&format!(". ~/{file}; (exit 4)")).await;
        assert_eq!(end.last().unwrap()["exitCode"], 4, "{end:?}");
        let run = alice.run("echo $hooks").await;
        assert_eq!(printed(&run), format!("{hooks}\r\n"), "{file}");
    }
    let end = alice.run("(exit 3)").await.pop().unwrap();
    assert_eq!(end["exitCode"], 3, "{end}");
    alice.in_step().await;
}

/// Without the hook that tells of its end, a command must not stay open.
#[tokio::test]
async fn hooks_that_are_taken_away_leave_a_plain_shell() {
    let Some(mut alice) = Person::new("bash", &[]).await else {
        return;
    };
    let run = alice.run("echo one").await;
    assert_eq!(printed(&run), "one\r\n");
    let away = "PROMPT_COMMAND=(:); echo a''way\r";
    alice.client.dispatch(T1, 901, input(away)).await;
    shows(&mut alice.client, T1, "away\r\n").await;
    let started = |m: &&Value| action_of(m, "terminal/commandExecuted");
    let before = alice.client.seen.iter().filter(started).count();
    alice.client.dispatch(T1, 902, input("echo tw''o\r")).await;
    shows(&mut alice.client, T1, "two\r\n").await;
    alice
        .client
        .dispatch(T1, 903, input("echo th''ree\r"))
        .await;
    shows(&mut alice.client, T1, "three\r\n").await;
    assert_eq!(alice.client.seen.iter().filter(started).count(), before);
    let state = alice.in_step().await;
    let parts = state["content"].as_array().unwrap();
    let open = |part: &Value| part["type"] == "command" && part["isComplete"] != true;
    assert!(!parts.iter().any(open), "{state}");
    let text = parts.last().unwrap()["value"].as_str().unwrap();
    assert!(text.contains("two\r\n") && text.contains("three\r\n"));
}

/// Options that make a shell stop or tell of every step must not do so for
/// Labby's lines.
#[tokio::test]
async fn labbys_lines_stop_no_shell() {
    let strict =
        "set -eE\ntrap 'errors=$((${errors-0}+1))' ERR\nset -o pipefail\n[[ -f none ]] && x=1\n";
    let zsh = "setopt err_exit\n[[ -f none ]] && x=1\n";
    for (name, files) in [
        ("bash", [(".bash_profile", strict), (".bash_logout", "")]),
        ("zsh", [(".zshenv", zsh), (".zshrc", zsh)]),
        ("zsh", [(".zshenv", ""), (".zshrc", zsh)]),
    ] {
        let Some(mut alice) = Person::new(name, &files).await else {
            continue;
        };
        assert_eq!(printed(&alice.run("echo one").await), "one\r\n");
        let run = alice.run("! true").await;
        assert_eq!(run.last().unwrap()["exitCode"], 1, "{name}: {run:?}");
        assert_eq!(
            printed(&alice.run("echo \"${errors-0}\"").await),
            "0\r\n",
            "{name}"
        );
    }
    let trap = "unset PROMPT_COMMAND PS0\ntrap 'errors=$((${errors-0}+1))' ERR\nPROMPT_COMMAND=:\n";
    let Some(mut alice) = Person::new("bash", &[(".bash_profile", trap)]).await else {
        return;
    };
    alice.run("false").await;
    let run = alice.run("echo \"$errors\"").await;
    assert_eq!(printed(&run), "1\r\n");
}

/// Whether `text` has what only a secret looks like.
fn has_secret(text: &str) -> bool {
    text.split(|c: char| !c.is_ascii_hexdigit())
        .any(|word| word.len() == 32)
}

#[tokio::test]
async fn a_trace_does_not_tell_what_the_hooks_do() {
    assert!(has_secret("a 0123456789abcdef0123456789abcdef'"));
    for (name, files) in [
        (
            "bash",
            [
                (".bash_profile", "unset PROMPT_COMMAND PS0\nset -x\n"),
                (".bash_logout", ""),
            ],
        ),
        ("zsh", [(".zshenv", "setopt xtrace\n"), (".zshrc", "")]),
        ("zsh", [(".zshenv", ""), (".zshrc", "")]),
        ("bash", [(".bash_profile", NONE), (".bash_logout", "")]),
    ] {
        let Some(mut alice) = Person::new(name, &files).await else {
            continue;
        };
        alice.run("set -x").await;
        let run = alice.run("echo one").await;
        let shown = printed(&run);
        assert!(shown.contains("one\r\n"), "{shown}");
        assert!(shown.matches("abby").count() <= 4, "{name}: {shown}");
        // The trace goes on for what the person runs.
        assert!(shown.contains("echo one"), "{name}: {shown}");
        let all = output(&alice.client, T1);
        assert!(!all.contains("]633") && !has_secret(&all), "{name}: {all}");
    }
}
