use futures::{SinkExt as _, StreamExt as _};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest as _};

/// A host sends a chat of any size as one frame, and tungstenite by itself
/// takes no more than 16 MiB in one.
#[tokio::test]
async fn open_peer_reads_a_large_chat_in_one_frame() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let bytes = 20 * 1024 * 1024;
    let peer = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        // A relay that refuses it closes the connection while this writes.
        drop(socket.send(Message::Text("x".repeat(bytes).into())).await);
        drop(socket.next().await);
    });
    let request = format!("ws://{address}/v1/agent-host");
    let request = request.into_client_request().unwrap();
    let mut opened = super::open_peer("peer", request).await.unwrap();
    let message = opened.next().await.expect("a message").expect("in full");
    assert_eq!(message.into_text().unwrap().len(), bytes);
    drop(opened.close(None).await);
    peer.await.unwrap();
}
