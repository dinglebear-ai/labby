use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn catalog_server(bodies: Vec<(String, bool)>) -> (String, tokio::task::JoinHandle<()>) {
    drop(rustls::crypto::ring::default_provider().install_default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/releases", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        for (index, (body, next)) in bodies.into_iter().enumerate() {
            let (mut stream, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
                .await
                .unwrap()
                .unwrap();
            let mut buffer = [0; 2048];
            let size = stream.read(&mut buffer).await.unwrap();
            let request = std::str::from_utf8(&buffer[..size]).unwrap();
            assert!(
                request.starts_with(&format!("GET /releases?per_page=100&page={} ", index + 1)),
                "{request}"
            );
            // An untrusted next-link URL must never become a request target.
            let link = if next {
                "Link: <http://127.0.0.2:9/steal>; rel=\"next\"\r\n"
            } else {
                ""
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{link}\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        }
    });
    (endpoint, task)
}

#[tokio::test]
async fn discovery_reaches_selected_release_on_second_page_without_following_link_host() {
    let dev = json!([{"tag_name":"v1.17.0-dev.10","draft":false,"prerelease":true,
        "assets":[{"name":ASSET},{"name":format!("{ASSET}.sha256")}]}]);
    let (endpoint, task) =
        catalog_server(vec![("[]".into(), true), (dev.to_string(), false)]).await;
    let releases = fetch_release_catalog(
        &reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap(),
        &endpoint,
        10,
    )
    .await
    .unwrap();
    assert_eq!(
        select_release(
            &releases,
            version("1.17.0-dev.2").unwrap(),
            UpdateChannel::Dev
        ),
        Some("v1.17.0-dev.10")
    );
    task.await.unwrap();
}

#[test]
fn manual_latest_uses_requested_platform_and_channel_without_newer_constraint() {
    let linux = "lab-aarch64-unknown-linux-gnu.tar.gz";
    let releases: Vec<Release> = serde_json::from_value(json!([
        {"tag_name":"v2.9.0","draft":false,"prerelease":false,
         "assets":[{"name":linux},{"name":format!("{linux}.sha256")}]},
        {"tag_name":"v2.10.0","draft":false,"prerelease":false,
         "assets":[{"name":ASSET},{"name":format!("{ASSET}.sha256")}]},
        {"tag_name":"v2.11.0","draft":false,"prerelease":false,
         "assets":[{"name":linux}]},
        {"tag_name":"v2.12.0-dev.2","draft":false,"prerelease":true,
         "assets":[{"name":linux},{"name":format!("{linux}.sha256")}]},
        {"tag_name":"v2.12.0-dev.10","draft":false,"prerelease":true,
         "assets":[{"name":linux},{"name":format!("{linux}.sha256")}]}
    ]))
    .unwrap();
    assert_eq!(
        select_release_for_asset(&releases, None, UpdateChannel::Stable, linux),
        Some("v2.9.0")
    );
    assert_eq!(
        select_release_for_asset(&releases, None, UpdateChannel::Stable, ASSET),
        Some("v2.10.0")
    );
    assert_eq!(
        select_release_for_asset(&releases, None, UpdateChannel::Dev, linux),
        Some("v2.12.0-dev.10")
    );
    assert_eq!(
        select_release_for_asset(
            &releases,
            Some(version("2.9.0").unwrap()),
            UpdateChannel::Stable,
            linux
        ),
        None
    );
}

#[tokio::test]
async fn incomplete_catalog_budget_never_reports_no_update() {
    let (endpoint, task) = catalog_server(vec![("[]".into(), true)]).await;
    let error = fetch_release_catalog(
        &reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap(),
        &endpoint,
        1,
    )
    .await
    .err()
    .unwrap();
    assert!(error.to_string().contains("Incomplete release discovery"));
    assert!(error.to_string().contains("1-page budget"));
    task.await.unwrap();
}
