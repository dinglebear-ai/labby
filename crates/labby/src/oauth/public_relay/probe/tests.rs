use super::*;

const TIMEOUT: Duration = Duration::from_secs(5);

#[tokio::test]
async fn a_listener_answers_and_a_closed_port_is_told_apart() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    assert!(matches!(
        probe_target("127.0.0.1", port, TIMEOUT).await,
        ProbeOutcome::Answering
    ));

    drop(listener);
    assert!(matches!(
        probe_target("127.0.0.1", port, TIMEOUT).await,
        ProbeOutcome::NotListening(_)
    ));
}
