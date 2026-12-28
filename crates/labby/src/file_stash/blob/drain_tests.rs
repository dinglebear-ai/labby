use super::*;

#[tokio::test]
async fn stash_upload_io_lease_survives_cancelled_waiter() {
    struct Lease;
    impl RuntimeDrainLease for Lease {}
    let lease = Arc::new(Lease);
    let weak = Arc::downgrade(&lease);
    let file = tempfile::tempfile().unwrap();
    let (entered, entered_rx) = tokio::sync::oneshot::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let waiter = tokio::spawn(upload_io(Some(lease), move || {
        entered.send(()).unwrap();
        release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        file.sync_all()
            .map_err(|_| FileStashStoreError::Unavailable)
    }));
    tokio::time::timeout(Duration::from_secs(5), entered_rx)
        .await
        .unwrap()
        .unwrap();
    waiter.abort();
    assert!(waiter.await.unwrap_err().is_cancelled());
    assert!(weak.upgrade().is_some());
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while weak.upgrade().is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn stash_download_read_worker_retains_lease_after_reader_drop() {
    struct Lease;
    impl RuntimeDrainLease for Lease {}
    let lease = Arc::new(Lease);
    let weak = Arc::downgrade(&lease);
    let file = Arc::new(tempfile::tempfile().unwrap());
    let worker_file = Arc::clone(&file);
    let file_weak = Arc::downgrade(&file);
    let (entered, entered_rx) = tokio::sync::oneshot::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let pending = spawn_download_read(Some(lease), move || {
        entered.send(()).unwrap();
        release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let mut buffer = vec![0; 8];
        let count = std::io::Read::read(&mut &*worker_file, &mut buffer)?;
        buffer.truncate(count);
        Ok(buffer)
    });
    let read = DownloadRead {
        pending: Some(pending),
        ..Default::default()
    };
    tokio::time::timeout(Duration::from_secs(5), entered_rx)
        .await
        .unwrap()
        .unwrap();
    drop(read);
    drop(file);
    assert!(weak.upgrade().is_some());
    assert!(file_weak.upgrade().is_some());
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while weak.upgrade().is_some() || file_weak.upgrade().is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn stash_download_read_preserves_completed_bytes_for_smaller_buffer() {
    use std::io::{Seek as _, Write as _};
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(b"abcdef").unwrap();
    file.rewind().unwrap();
    let file = Arc::new(file);
    let worker_file = Arc::clone(&file);
    // Model a real read already scheduled for a larger buffer. The next
    // poll is allowed to replace that buffer with a smaller one.
    let pending = spawn_download_read(None, move || {
        let mut bytes = vec![0; 4];
        std::io::Read::read_exact(&mut &*worker_file, &mut bytes)?;
        Ok(bytes)
    });
    let mut read = DownloadRead {
        pending: Some(pending),
        ..Default::default()
    };
    for expected in [
        b"ab".as_slice(),
        b"cd".as_slice(),
        b"ef".as_slice(),
        b"".as_slice(),
    ] {
        let mut bytes = [0; 2];
        let mut buf = ReadBuf::new(&mut bytes);
        std::future::poll_fn(|cx| read.poll_read(cx, &mut buf, &file, None))
            .await
            .unwrap();
        assert_eq!(buf.filled(), expected);
    }
}
