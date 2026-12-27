use std::path::Path;

use super::describe;

#[test]
fn another_labby_is_named_as_one() {
    for executable in ["/usr/local/bin/labby", "/usr/local/bin/labby (deleted)"] {
        assert_eq!(
            describe(42, Path::new(executable)),
            "another Labby server (pid 42, /usr/local/bin/labby)"
        );
    }
    assert_eq!(
        describe(42, Path::new("/opt/science/lab")),
        "`lab` (pid 42, /opt/science/lab)"
    );
}

/// A copy of `sleep` named `lab` inherits the listening socket, so it is the
/// program that holds the port.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_unrelated_program_named_lab_keeps_running_and_its_port() {
    use std::os::unix::process::CommandExt as _;

    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("lab");
    std::fs::copy("/bin/sleep", &program).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut child = std::process::Command::new(&program)
        .arg0("sleep")
        .arg("60")
        .stdin(std::process::Stdio::from(std::os::fd::OwnedFd::from(
            listener,
        )))
        .spawn()
        .unwrap();

    let result = super::super::bind_http_listener("127.0.0.1", port).await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let ended = child.try_wait().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();

    assert_eq!(ended, None, "the program was stopped");
    let error = result.expect_err("the port is taken").to_string();
    assert!(
        error.contains(&format!("`lab` (pid {}", child.id())),
        "{error}"
    );
}
