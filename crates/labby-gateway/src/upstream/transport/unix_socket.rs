//! HTTP client for an upstream behind a Unix-domain socket.
//!
//! Only the connection differs from an HTTP upstream: `BodyCappedHttpClient`
//! handles the messages, so rate limits, response budgets, scope challenges and
//! SEP-2243 headers follow the same rules on both.

use labby_runtime::gateway_config::UpstreamConfig;

/// A client that sends every request to the upstream's socket, and the URL to
/// ask it for. That URL gives the request target and `Host`; it is always
/// `http`, because the socket itself carries no TLS.
#[cfg(unix)]
pub(crate) fn client(config: &UpstreamConfig) -> anyhow::Result<(reqwest::Client, String)> {
    let name = &config.name;
    let socket_path = config.socket_path.as_deref().ok_or_else(|| {
        anyhow::anyhow!("upstream {name} Unix socket transport has no socket_path")
    })?;
    let url = config
        .url
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("upstream {name} Unix socket transport has no url"))?;
    let mut url = url::Url::parse(url)
        .map_err(|error| anyhow::anyhow!("invalid Unix socket upstream URL for {name}: {error}"))?;
    url.set_scheme("http")
        .map_err(|()| anyhow::anyhow!("invalid Unix socket upstream URL for {name}"))?;

    // Linux writes an abstract socket's name after a leading NUL byte.
    let address = match socket_path.strip_prefix('@') {
        Some(abstract_name) => format!("\0{abstract_name}"),
        None => socket_path.to_string(),
    };
    // Needed before any client is built: see `UpstreamPool::new`.
    drop(rustls::crypto::ring::default_provider().install_default());
    let client = reqwest::Client::builder()
        .unix_socket(address)
        .connect_timeout(super::super::pool::DEFAULT_REQUEST_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        // The connection never uses a proxy, but its credentials would be sent.
        .no_proxy()
        .build()?;
    Ok((client, url.into()))
}

#[cfg(not(unix))]
pub(crate) fn client(config: &UpstreamConfig) -> anyhow::Result<(reqwest::Client, String)> {
    anyhow::bail!(
        "upstream {} uses unix_socket, which is unsupported on this platform",
        config.name
    )
}

#[cfg(all(test, unix))]
mod tests {
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::Arc;

    use labby_runtime::gateway_config::UpstreamTransport;
    use rmcp::model::ClientJsonRpcMessage;
    use rmcp::transport::streamable_http_client::{
        StreamableHttpClient as _, StreamableHttpError, StreamableHttpPostResponse,
    };

    use super::*;
    use crate::upstream::http_client::BodyCappedHttpClient;

    fn socket_config(socket: &Path, url: &str) -> UpstreamConfig {
        let mut config = crate::upstream::pool::testsupport::test_upstream_config();
        config.transport = Some(UpstreamTransport::UnixSocket);
        config.socket_path = Some(socket.to_string_lossy().into_owned());
        config.url = Some(url.to_string());
        config
    }

    fn capped(socket: &Path, max_bytes: usize) -> BodyCappedHttpClient {
        let config = socket_config(socket, "http://local.test/mcp");
        BodyCappedHttpClient::new(client(&config).unwrap().0, max_bytes)
    }

    #[tokio::test]
    async fn unix_scope_challenge_is_observed_without_replaying_the_request() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for challenges in [
            "WWW-Authenticate: Bearer error=\"insufficient_scope\", scope=\"files:write\"",
            "WWW-Authenticate: Basic realm=\"local, proxy\"\r\nWWW-Authenticate: Bearer error=\"insufficient_scope\", scope=\"files:write\"",
            "WWW-Authenticate: Bearer error=\"insufficient_scope\", scope=\"files:write\"\r\nWWW-Authenticate: Basic realm=\"proxy\"",
            "WWW-Authenticate: Basic realm=\"local, proxy\", Bearer error=\"insufficient_scope\", scope=\"files:write\"",
            "WWW-Authenticate: Bearer realm=\"other\"\r\nWWW-Authenticate: Bearer error=\"insufficient_scope\", scope=\"files:write\"",
        ] {
            let directory = tempfile::tempdir().unwrap();
            let socket = directory.path().join("scope.sock");
            let listener = tokio::net::UnixListener::bind(&socket).unwrap();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buffer = [0_u8; 4096];
                loop {
                    let read = stream.read(&mut buffer).await.unwrap();
                    assert!(read > 0);
                    request.extend_from_slice(&buffer[..read]);
                    assert!(request.len() < 16 * 1024);
                    if let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&request[..end]);
                        let length = headers
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        if request.len() >= end + 4 + length {
                            break;
                        }
                    }
                }
                let response = format!(
                    "HTTP/1.1 403 Forbidden\r\n{challenges}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                stream.write_all(response.as_bytes()).await.unwrap();
                stream.flush().await.unwrap();
            });
            let observed = Arc::new(std::sync::Mutex::new(Vec::new()));
            let recorded = Arc::clone(&observed);
            let client =
                capped(&socket, 1024).with_scope_challenge_handler(Arc::new(move |scope| {
                    recorded.lock().unwrap().push(scope)
                }));
            let request = serde_json::from_value(
                serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
            )
            .unwrap();
            let result = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                client.post_message(
                    "http://local.test/mcp".into(),
                    request,
                    None,
                    None,
                    HashMap::new(),
                ),
            )
            .await
            .unwrap();
            assert!(matches!(
                result,
                Err(StreamableHttpError::InsufficientScope(_))
            ));
            assert_eq!(*observed.lock().unwrap(), vec!["files:write"]);
            tokio::time::timeout(std::time::Duration::from_secs(5), server)
                .await
                .unwrap()
                .unwrap();
        }
    }

    #[test]
    fn the_url_keeps_its_host_path_and_query_and_is_plain_http() {
        let url = |url: &str| {
            client(&socket_config(Path::new("/tmp/mcp.sock"), url))
                .unwrap()
                .1
        };
        assert_eq!(
            url("http://cortex.internal/mcp?tenant=infra"),
            "http://cortex.internal/mcp?tenant=infra"
        );
        assert_eq!(url("https://cortex.internal"), "http://cortex.internal/");
    }

    /// Runs in a child process, because the proxy comes from the environment.
    #[tokio::test]
    async fn a_redirect_is_not_followed_and_no_proxy_credentials_are_sent() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        const CHILD: &str = "LABBY_TEST_UNIX_SOCKET_PROXY_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "upstream::transport::unix_socket::tests::a_redirect_is_not_followed_and_no_proxy_credentials_are_sent"])
                .env(CHILD, "1")
                .env("HTTP_PROXY", "http://made-up:made-up@127.0.0.1:9")
                .env("ALL_PROXY", "http://made-up:made-up@127.0.0.1:9")
                .env_remove("NO_PROXY")
                .env_remove("no_proxy")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let directory = tempfile::tempdir_in("/tmp").unwrap();
        let socket = directory.path().join("mcp.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = vec![0_u8; 4096];
            let read = stream.read(&mut request).await.unwrap();
            stream
                .write_all(b"HTTP/1.1 307 Temporary Redirect\r\nLocation: http://local.test/other\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
            let again =
                tokio::time::timeout(std::time::Duration::from_millis(500), listener.accept())
                    .await;
            assert!(again.is_err(), "the redirect was followed");
            String::from_utf8_lossy(&request[..read]).to_ascii_lowercase()
        });
        let error = capped(&socket, 1024)
            .post_message(
                "http://local.test/mcp".into(),
                serde_json::from_value(
                    serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
                )
                .unwrap(),
                None,
                None,
                HashMap::new(),
            )
            .await
            .err()
            .expect("a redirect is no answer");
        assert!(error.to_string().contains("HTTP 307"), "{error}");
        let request = server.await.unwrap();
        assert!(request.starts_with("post /mcp "), "{request}");
        assert!(!request.contains("proxy-authorization"), "{request}");
    }

    #[tokio::test]
    async fn unix_socket_adapter_keeps_the_large_skills_budget() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        use tokio::net::UnixListener;

        let directory = tempfile::Builder::new()
            .prefix("lb-uds-skill-")
            .tempdir_in("/tmp")
            .unwrap();
        let socket = directory.path().join("mcp.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let padding_len = 17 * 1024 * 1024;
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 4096];
            assert!(stream.read(&mut request).await.unwrap() > 0);
            let body = serde_json::to_vec(&serde_json::json!({
                "jsonrpc":"2.0", "id":1,
                "result":{"resultType":"complete", "skills":[], "_meta":{"padding":"x".repeat(padding_len)}}
            })).unwrap();
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            stream.write_all(&body).await.unwrap();
        });
        let client = capped(&socket, 24 * 1024 * 1024);
        let response = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            client.post_message(
                "http://local.test/mcp".into(),
                serde_json::from_value(
                    serde_json::json!({"jsonrpc":"2.0","id":1,"method":"skills/list","params":{}}),
                )
                .unwrap(),
                None,
                None,
                HashMap::new(),
            ),
        )
        .await
        .expect("bounded response")
        .expect("native Skills response above the SDK default");
        let message = match response {
            StreamableHttpPostResponse::Json(message, _) => Some(message),
            _ => None,
        }
        .expect("expected native JSON");
        assert_eq!(
            serde_json::to_value(message).unwrap()["result"]["_meta"]["padding"]
                .as_str()
                .unwrap()
                .len(),
            padding_len
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn unix_socket_adapter_forwards_response_body_cap() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        use tokio::net::UnixListener;

        let tempdir = tempfile::Builder::new()
            .prefix("lb-uds-cap-")
            .tempdir_in("/tmp")
            .expect("short temporary directory");
        let socket_path = tempdir.path().join("mcp.sock");
        let listener = UnixListener::bind(&socket_path).expect("bind Unix socket");
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept request");
            let mut request = [0_u8; 4096];
            let read = stream.read(&mut request).await.expect("read request");
            assert!(read > 0, "client must send an HTTP request");
            let body = vec![b'x'; 1024];
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream
                .write_all(head.as_bytes())
                .await
                .expect("write headers");
            stream.write_all(&body).await.expect("write body");
            stream.flush().await.expect("flush response");
        });

        let message: ClientJsonRpcMessage = serde_json::from_value(serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "server/discover",
            "params": {}
        }))
        .expect("valid request");
        let client = capped(&socket_path, 128);
        let error = client
            .post_message(
                Arc::from("http://local.test/mcp"),
                message,
                None,
                None,
                HashMap::new(),
            )
            .await
            .expect_err("oversized response must fail before JSON decoding");
        assert!(
            error
                .to_string()
                .contains("response_too_large: declared 1024 bytes, max 128"),
            "unexpected error: {error}"
        );

        server.await.expect("Unix response-cap server task");
    }
}
