use super::*;

fn page(runtime: &Arc<FileStashRuntime>, person: &str, subject: &str) -> RunApprovalPage {
    RunApprovalPage {
        runtime: Arc::clone(runtime),
        base: "https://labby.example".to_owned(),
        person: PrincipalId::for_test(person),
        caller: json!({ "subject": subject }),
    }
}

fn waiting(answer: PageAnswer) -> String {
    match answer {
        PageAnswer::Waiting { address, .. } => address
            .strip_prefix("https://labby.example/approve/?id=")
            .unwrap()
            .to_owned(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_yes_on_the_page_lets_that_call_of_that_caller_go_once() {
    let runtime = Arc::new(FileStashRuntime::blocked());
    let approvals = runtime.approvals();
    let agent = page(&runtime, "ann", "agent");
    let send = json!({"tool": "mail::send", "arguments": {"to": "bo"}});
    let id = waiting(agent.ask("Send?", &send));
    assert_eq!(waiting(agent.ask("Send?", &send)), id, "one question");
    assert!(!agent.answered("Send?", &send));
    assert!(approvals.answer("bea", &id, true).is_none(), "not theirs");
    approvals.answer("ann", &id, true).unwrap();
    assert!(agent.answered("Send?", &send));

    let other = json!({"tool": "mail::send", "arguments": {"to": "cy"}});
    assert!(!agent.answered("Send?", &other), "other arguments");
    assert!(!agent.answered("Really send?", &send), "other question");
    assert!(
        !page(&runtime, "ann", "second agent").answered("Send?", &send),
        "other caller"
    );

    assert_eq!(agent.ask("Send?", &send), PageAnswer::Approved);
    let again = waiting(agent.ask("Send?", &send));
    assert_ne!(again, id, "a yes counts once");
    approvals.answer("ann", &again, false).unwrap();
    assert_eq!(agent.ask("Send?", &send), PageAnswer::Declined);

    let open = waiting(agent.ask("Send?", &send));
    agent.withdraw("Send?", &other);
    assert_eq!(waiting(agent.ask("Send?", &send)), open, "another call");
    agent.withdraw("Send?", &send);
    assert!(
        approvals.answer("ann", &open, true).is_none(),
        "answered in the app, so the link is dead"
    );
}
