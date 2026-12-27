use super::*;

async fn silence(pulse: &Pulse) -> Duration {
    let since = Instant::now();
    assert_eq!(pulse.hear(std::future::pending::<()>()).await, None);
    since.elapsed()
}

#[tokio::test(start_paused = true)]
async fn silence_ends_a_connection() {
    let pulse = Pulse::default();
    assert_eq!(pulse.hear(async { 1 }).await, Some(1));
    let late = tokio::time::sleep(PING_EVERY * 5 / 2);
    assert_eq!(pulse.hear(late).await, Some(()));
    assert_eq!(silence(&pulse).await, SILENT_FOR);
}

#[tokio::test(start_paused = true)]
async fn what_is_still_to_take_gives_time_until_it_is_taken() {
    let pulse = Pulse::default();
    let text = "x".repeat(usize::try_from(SLOWEST).unwrap() * 100);
    let more = Duration::from_secs(100);
    let first = pulse.ping();
    // Sent while somebody listens already.
    let sends = async {
        tokio::time::sleep(PING_EVERY).await;
        pulse.pong(&first);
        pulse.sends(&text);
    };
    let ((), took) = tokio::join!(sends, silence(&pulse));
    assert_eq!(took, SILENT_FOR + more);

    // More after the ping changes nothing.
    let second = pulse.ping();
    pulse.sends(&text);
    pulse.ping();
    assert_eq!(silence(&pulse).await, SILENT_FOR + more);
    // An answer to the first of them leaves what came after it.
    pulse.pong(&second);
    assert_eq!(silence(&pulse).await, SILENT_FOR + more);
    pulse.pong(&pulse.ping());
    assert_eq!(silence(&pulse).await, SILENT_FOR);
}

#[tokio::test(start_paused = true)]
async fn an_answer_to_nothing_is_no_answer() {
    let pulse = Pulse::default();
    pulse.sends(&"x".repeat(usize::try_from(SLOWEST).unwrap() * 10));
    let late = pulse.ping();
    pulse.pong(&late);
    for odd in [&b""[..], b"1", &[0; 8], &[255; 8], &[0; 125]] {
        pulse.pong(odd);
        assert_eq!(silence(&pulse).await, SILENT_FOR, "{odd:?}");
    }
}
