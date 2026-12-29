use super::*;

#[test]
fn local_terminal_checker_reaps_exact_child_and_joins_idle_relay() {
    let spawn = RunnerSpawn {
        program: "/bin/sh".into(),
        args: vec![
            "-c".into(),
            format!(
                r#"read -r _; echo '{{"type":"protocol_version","version":{RUNNER_PROTOCOL_VERSION}}}'; while read -r _; do echo '{{"type":"checked","problem":null}}'; done"#
            ),
        ],
    };
    let mut checker = Checker::start(&spawn, start_deadline()).unwrap();
    assert!(
        checker
            .check("async () => 1", Duration::from_secs(1))
            .unwrap()
            .is_none()
    );
    let pid = nix::unistd::Pid::from_raw(checker.runner.id().try_into().unwrap());
    assert!(nix::sys::signal::kill(pid, None).is_ok());
    assert!(checker.finish_for_receipt());
    assert!(nix::sys::signal::kill(pid, None).is_err());
}

#[test]
fn terminal_observation_has_bounded_unknown_and_exact_success() {
    let deadline = Instant::now();
    assert!(!poll_until(deadline, || None));
    assert!(!poll_until(deadline, || Some(false)));
    assert!(poll_until(deadline, || Some(true)));
}
