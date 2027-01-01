use super::*;

/// Answers that arrive slowly occupy only what they have delivered, so
/// neither calls to another server nor its catalog listing wait for them.
#[tokio::test]
async fn slow_answers_from_one_server_leave_other_servers_usable() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let slow_url: Arc<str> = format!("http://{}/mcp", listener.local_addr().unwrap()).into();
    let (answering, mut answers) = tokio::sync::mpsc::unbounded_channel();
    let slow_server = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            assert!(stream.read(&mut [0_u8; 4096]).await.unwrap() > 0);
            stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 3000000\r\n\r\n{")
                    .await
                    .unwrap();
            tokio::spawn(async move {
                let _open = stream;
                std::future::pending::<()>().await;
            });
            answering.send(()).unwrap();
        }
    });
    let healthy = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[]}}"#,
            "application/json",
        ))
        .mount(&healthy)
        .await;
    let max_bytes = 24 * 1024 * 1024;
    let slow_client = build(max_bytes);
    let mut slow_calls = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let client = slow_client.clone();
        let url = Arc::clone(&slow_url);
        slow_calls.spawn(async move {
            let call = jsonrpc_request_with_method("tools/call");
            drop(
                client
                    .post_message(url, call, None, None, HashMap::new())
                    .await,
            );
        });
        answers.recv().await.unwrap();
    }

    for rpc in ["tools/call", "tools/list"] {
        build(max_bytes)
            .post_message(
                format!("{}/mcp", healthy.uri()).into(),
                jsonrpc_request_with_method(rpc),
                None,
                None,
                HashMap::new(),
            )
            .await
            .unwrap_or_else(|error| panic!("{rpc} on the other server: {error}"));
    }
    slow_calls.shutdown().await;
    slow_server.abort();
}

/// A full round of parallel calls whose answers together exceed the
/// upstream's share: they finish one after another instead of all waiting
/// for bytes that the others hold.
#[tokio::test(flavor = "multi_thread")]
async fn large_answers_arriving_together_all_complete() {
    drop(rustls::crypto::ring::default_provider().install_default());
    let answer = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": {"content": [{"type": "text", "text": "x".repeat(10_000_000)}]},
    })
    .to_string();
    for content_type in [JSON_MIME_TYPE, EVENT_STREAM_MIME_TYPE] {
        let body = if content_type == JSON_MIME_TYPE {
            answer.clone()
        } else {
            format!("data: {answer}\n\n")
        };
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(body, content_type))
            .mount(&server)
            .await;
        let client = BodyCappedHttpClient::new(reqwest::Client::new(), 24 * 1024 * 1024)
            .for_upstream(content_type);
        let mut calls = tokio::task::JoinSet::new();
        for _ in 0..8 {
            let client = client.clone();
            let url = Arc::from(server.uri());
            calls.spawn(async move {
                let call = jsonrpc_request_with_method("tools/call");
                match client
                    .post_message(url, call, None, None, HashMap::new())
                    .await
                    .map_err(|error| error.to_string())?
                {
                    StreamableHttpPostResponse::Json(..) => Ok(()),
                    StreamableHttpPostResponse::Sse(mut events, _) => {
                        let event = events.next().await.ok_or("no event")?;
                        event.map(drop).map_err(|error| error.to_string())
                    }
                    _ => Err("no answer".to_string()),
                }
            });
        }
        let outcomes = calls.join_all().await;
        assert_eq!(outcomes, vec![Ok(()); 8], "{content_type}");
    }
}
