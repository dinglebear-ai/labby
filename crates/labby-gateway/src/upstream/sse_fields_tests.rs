use std::convert::Infallible;

use futures::StreamExt as _;
use sse_stream::{Sse, SseStream};

use super::*;

async fn parse(chunks: Vec<Bytes>) -> Vec<Sse> {
    let chunks = futures::stream::iter(chunks.into_iter().map(Ok::<_, Infallible>));
    SseStream::from_bytes_stream(normalize(chunks).boxed())
        .map(|event| event.expect("a valid event"))
        .collect()
        .await
}

#[tokio::test]
async fn unknown_and_repeated_fields_leave_the_message_intact() {
    for (fields, expected) in [
        ("foo: bar", Sse::default()),
        ("foo", Sse::default()),
        ("Data: ignored", Sse::default()),
        (": comment", Sse::default()),
        (
            "event: ping\nevent: message",
            Sse::default().event("message"),
        ),
        ("id: old\nid: new", Sse::default().id("new")),
        ("id: good\nid: bad\0id", Sse::default().id("good")),
        ("retry: 1\nretry:20", Sse::default().retry(20)),
        ("retry: 37\nretry: abc\nretry: -1", Sse::default().retry(37)),
    ] {
        let body = Bytes::from(format!("{fields}\ndata: ok\n\n"));
        assert_eq!(parse(vec![body]).await, [expected.data("ok")], "{fields:?}");
    }
}

#[tokio::test]
async fn lines_do_not_depend_on_where_chunks_end() {
    let body = Bytes::from_static(
        "\u{feff}data: 한:글\r\n: comment\rdata\rdata:end\nfoo: x\n\
         event: ping\nevent: message\rid:1\nretry:10\r\r\
         data: second\r\n\r\ndata: unfinished\n"
            .as_bytes(),
    );
    for split in 0..=body.len() {
        let events = parse(vec![body.slice(..split), body.slice(split..)]).await;
        assert_eq!(
            events,
            [
                Sse::default()
                    .data("한:글\n\nend")
                    .event("message")
                    .id("1")
                    .retry(10),
                Sse::default().data("second"),
            ],
            "split at byte {split}"
        );
    }
}

#[tokio::test]
async fn text_that_is_not_utf8_is_refused_and_does_not_grow() {
    let body = Bytes::from_static(b"data: \xff\xff\n\n");
    let chunks = futures::stream::iter([Ok::<_, Infallible>(body.clone())]);
    let output = normalize(chunks).boxed().next().await.unwrap().unwrap();
    assert_eq!(output, body);
    let chunks = futures::stream::iter([Ok::<_, Infallible>(body)]);
    let mut events = SseStream::from_bytes_stream(normalize(chunks).boxed());
    assert!(events.next().await.unwrap().is_err());
}
