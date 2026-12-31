use super::*;
use tokio::sync::Notify;

/// Keeps one at a time, when it is told to.
struct Slow(Arc<Notify>, mpsc::UnboundedSender<u64>);

impl Keeper for Slow {
    fn max_bytes(&self) -> u64 {
        10
    }

    fn keep(&self, made: MadeArtifact) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            self.0.notified().await;
            self.1.send(made.size).unwrap();
        })
    }
}

fn waiting(size: u64) -> Waiting {
    let about = About {
        owner: OwnerId::new("alice"),
        id: "id".into(),
        session: "ahp-session:/s".into(),
        chat: "ahp-chat:/c".into(),
        agent: "claude",
        title: "Title".into(),
        name: "a.html".into(),
        content_type: None,
    };
    let content = (tempfile::tempfile().unwrap(), size);
    Waiting { about, content }
}

#[tokio::test]
async fn what_waits_is_bounded_by_its_bytes_and_makes_room_when_kept() {
    let next = Arc::new(Notify::new());
    let (sender, mut kept) = mpsc::unbounded_channel();
    let keeping = Keeping::start(Arc::new(Slow(Arc::clone(&next), sender)));
    // The last of these has no room.
    for size in [10, 9, 10, 10, 2] {
        keeping.hand_over(waiting(size));
    }
    next.notify_one();
    assert_eq!(kept.recv().await, Some(10));
    while keeping.waiting_bytes.load(Ordering::Relaxed) > 29 {
        tokio::task::yield_now().await;
    }
    keeping.hand_over(waiting(3));
    for size in [9, 10, 10, 3] {
        next.notify_one();
        assert_eq!(kept.recv().await, Some(size));
    }
}
