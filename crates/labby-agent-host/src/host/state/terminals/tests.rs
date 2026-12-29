#![allow(clippy::panic)] // a test's own failure

use super::*;

fn state() -> TerminalState {
    serde_json::from_value(json!({
        "title": "", "content": [], "lifecycle": {"status": "running"},
        "claim": {"kind": "client", "clientId": "c1"},
    }))
    .unwrap()
}

/// Apply an action as the host does.
fn apply(state: &mut TerminalState, news: Value) {
    ahp::reducers::apply_action_to_terminal(state, &action(news));
    trim(&mut state.content);
}

fn data(text: &str) -> Value {
    json!({"type": "terminal/data", "data": text})
}

fn start(id: &str) -> Value {
    json!({"type": "terminal/commandExecuted", "commandId": id, "commandLine": id, "timestamp": 1})
}

fn end(id: &str) -> Value {
    json!({"type": "terminal/commandFinished", "commandId": id, "exitCode": 0})
}

fn all(state: &TerminalState) -> usize {
    state.content.iter().map(weight).sum()
}

#[test]
fn output_is_cut_at_a_line() {
    let mut state = state();
    for n in 0..100_000 {
        apply(&mut state, data(&format!("line ü {n}\n")));
        assert!(all(&state) <= 2 * SCROLLBACK + PART);
    }
    let [TerminalContentPart::Unclassified(part)] = &state.content[..] else {
        panic!("one part");
    };
    assert!(part.value.starts_with("line ü ") && part.value.ends_with("line ü 99999\n"));
    assert!(part.value.len() > SCROLLBACK / 2);
}

#[test]
fn many_commands_take_no_more_room_than_one() {
    let mut state = state();
    for n in 0..20_000 {
        let id = format!("c{n}");
        apply(&mut state, start(&id));
        if n % 3 == 0 {
            apply(&mut state, data("some output\n"));
        }
        apply(&mut state, end(&id));
        assert!(all(&state) <= 2 * SCROLLBACK + 2 * PART);
    }
    let Some(TerminalContentPart::Command(last)) = state.content.last() else {
        panic!("a command");
    };
    assert_eq!(last.command_id, "c19999");
    assert!(last.is_complete);
}

#[test]
fn a_command_that_runs_keeps_its_part() {
    let mut state = state();
    apply(&mut state, data(&"prompt\n".repeat(1000)));
    apply(&mut state, start("one"));
    for _ in 0..200 {
        apply(&mut state, data(&"output\n".repeat(1000)));
    }
    apply(&mut state, end("one"));
    let [TerminalContentPart::Command(only)] = &state.content[..] else {
        panic!("only the command: {}", state.content.len());
    };
    assert_eq!(
        (only.command_line.as_str(), only.exit_code),
        ("one", Some(0))
    );
    assert!(only.output.starts_with("output\n"));
    // Two large ones: what is over comes from the first.
    apply(&mut state, start("two"));
    apply(&mut state, data(&"x".repeat(SCROLLBACK)));
    let ids: Vec<_> = state
        .content
        .iter()
        .map(|part| match part {
            TerminalContentPart::Command(command) => command.command_id.as_str(),
            _ => "",
        })
        .collect();
    assert_eq!(ids.last(), Some(&"two"));
    assert!(all(&state) <= 2 * SCROLLBACK);
}

#[test]
fn a_screen_that_is_cleared_while_a_command_runs_goes_on() {
    let mut state = state();
    apply(&mut state, start("one"));
    apply(&mut state, data("before\n"));
    apply(&mut state, json!({"type": "terminal/cleared"}));
    assert_eq!(all(&state), 0);
    // Its part is gone, so its output is that of no command.
    for _ in 0..200 {
        apply(&mut state, data(&"more\n".repeat(1000)));
        assert!(all(&state) <= 2 * SCROLLBACK + PART);
    }
    apply(&mut state, end("one"));
    apply(&mut state, start("two"));
    apply(&mut state, data("two's\n"));
    apply(&mut state, end("two"));
    apply(&mut state, data("prompt"));
    let [
        TerminalContentPart::Unclassified(left),
        TerminalContentPart::Command(two),
        TerminalContentPart::Unclassified(prompt),
    ] = &state.content[..]
    else {
        panic!("{} parts", state.content.len());
    };
    assert!(left.value.ends_with("more\n"));
    assert_eq!(
        (two.command_id.as_str(), two.output.as_str()),
        ("two", "two's\n")
    );
    assert!(two.is_complete);
    assert_eq!(prompt.value, "prompt");
}
