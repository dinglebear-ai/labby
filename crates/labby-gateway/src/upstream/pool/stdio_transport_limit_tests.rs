//! What one answer above the size limit does to the others.

use rmcp::model::{JsonRpcMessage, RequestId};

use super::*;

#[tokio::test]
async fn an_answer_above_the_limit_fails_alone_and_the_next_one_arrives() {
    let line = |id: u32, text: &str| {
        format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"text\":\"{text}\"}}}}\n")
    };
    // Longer than the transport's read buffer, so the limit is met mid-line.
    let output = line(1, &"x".repeat(100_000)) + &line(2, "small");
    let mut transport = bounded_stdio_transport(
        std::io::Cursor::new(output.into_bytes()),
        tokio::io::sink(),
        50_000,
    );

    let big = transport.receive().await;
    assert!(
        matches!(&big, Some(JsonRpcMessage::Error(error)) if error.id == Some(RequestId::Number(1))),
        "the caller of the big answer gets no error: {big:?}"
    );
    let next = transport.receive().await;
    assert!(
        matches!(&next, Some(JsonRpcMessage::Response(answer)) if answer.id == RequestId::Number(2)),
        "the connection ended after the big answer: {next:?}"
    );
}
