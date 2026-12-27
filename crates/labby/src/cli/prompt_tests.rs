use std::os::unix::process::ExitStatusExt as _;
use std::process::Command;

use nix::sys::signal::{Signal, raise};

const CHILD: &str = "LABBY_TEST_INTERRUPTED_MENU";

/// Not a check by itself: the test below runs it in a process of its own,
/// because the signal ends that process.
#[test]
fn interrupted_menu_child() {
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    let term = dialoguer::console::Term::stderr();
    let answer: dialoguer::Result<()> = super::menu(|| {
        term.hide_cursor()?;
        // What the menu library does when it reads Ctrl-C.
        raise(Signal::SIGINT).unwrap();
        Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into())
    });
    panic!("the interrupt did not end the process: {answer:?}");
}

#[test]
fn an_interrupted_menu_shows_the_cursor_before_the_signal_ends_the_process() {
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "cli::prompt::tests::interrupted_menu_child",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.signal(),
        Some(Signal::SIGINT as i32),
        "{stderr}"
    );
    let hidden = stderr.rfind("\x1b[?25l").expect("the menu hid the cursor");
    let shown = stderr.rfind("\x1b[?25h");
    assert!(shown.is_some_and(|shown| shown > hidden), "{stderr:?}");
}
