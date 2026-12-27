use super::*;

/// A side that never reads, and a large message to one that does.
#[tokio::test]
async fn a_side_that_does_not_read_is_not_waited_for_forever() {
    let mut relayed = Relayed::new().await;
    let peer = &mut relayed.peer;
    let much = async {
        loop {
            if peer.send(text(&"x".repeat(1000))).await.is_err() {
                break;
            }
        }
    };
    // Until the sockets between them are full.
    tokio::time::timeout(Duration::from_secs(3), much)
        .await
        .unwrap_err();
    assert!(relayed.ended_by.try_recv().is_err());
    tokio::time::pause();
    tokio::time::sleep(WRITE_LIMIT + MOST_AHEAD + CLOSE_LIMIT + Duration::from_secs(1)).await;
    assert_eq!(relayed.ended_by.try_recv(), Ok("client"));

    let mut relayed = Relayed::new().await;
    for _ in 0..200 {
        relayed.client.send(text(&"x".repeat(1000))).await.unwrap();
    }
    tokio::time::sleep(WRITE_LIMIT + MOST_AHEAD + CLOSE_LIMIT + Duration::from_secs(1)).await;
    assert_eq!(relayed.ended_by.recv().await, Some("peer"));
}

/// Whether a message is waited for that takes this long to be written.
async fn waits(pace: &mut Pace, bytes: usize, takes: Duration) -> bool {
    let slow = async {
        tokio::time::sleep(takes).await;
        Ok::<_, ()>(())
    };
    pace.sent(bytes, slow).await
}

#[tokio::test(start_paused = true)]
async fn a_large_message_has_longer_to_arrive() {
    let two = WRITE_LIMIT * 2;
    assert!(waits(&mut Pace::default(), 4 << 20, two).await);
    assert!(!waits(&mut Pace::default(), 1000, two).await);
    assert!(!Pace::default().sent(1000, async { Err(()) }).await);
}

/// The next buffer takes a large message at once, and nothing more until
/// it has passed that on.
#[tokio::test(start_paused = true)]
async fn a_small_message_can_wait_behind_a_large_one() {
    let two = WRITE_LIMIT * 2;
    let mut pace = Pace::default();
    assert!(waits(&mut pace, 4 << 20, Duration::ZERO).await);
    assert!(waits(&mut pace, 1000, two).await);
    // By now the large one is long through.
    tokio::time::sleep(two).await;
    assert!(!waits(&mut pace, 1000, two).await);

    // However much a side took before, it is not waited for much longer.
    let mut pace = Pace::default();
    assert!(waits(&mut pace, 1 << 30, Duration::ZERO).await);
    let longest = WRITE_LIMIT + MOST_AHEAD;
    assert!(!waits(&mut pace, 0, longest + Duration::from_secs(1)).await);
}
