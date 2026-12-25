//! Exercise native Skills through real Labby servers and production clients.
#![cfg(all(feature = "gateway", feature = "skills"))]
#![allow(dead_code, clippy::panic)]

#[path = "support/evidence.rs"]
mod evidence;
#[path = "support/live_labby.rs"]
mod live_labby;
#[path = "support/skills_oauth.rs"]
mod skills_oauth;

use labby_gateway::upstream::http_client::BodyCappedHttpClient;
use rmcp::model::{CallToolRequestParams, ProtocolVersion, ReadResourceRequestParams};
use rmcp::model::{
    GetSkillRequestParams, GetSkillResult as SkillsGetResult, ListSkillsResult as SkillsListResult,
    PaginatedRequestParams,
};
use rmcp::service::{ClientLifecycleMode, ClientServiceExt};
use rmcp::transport::streamable_http_client::{
    StreamableHttpClientTransportConfig, StreamableHttpClientWorker,
};
use serde_json::json;
use std::time::Duration;

fn pagination(cursor: Option<String>) -> Option<PaginatedRequestParams> {
    let mut params = PaginatedRequestParams::default();
    params.cursor = cursor;
    Some(params)
}

async fn verify_http_skills(endpoint: &str, expected_uri: &str, directory_read: bool) {
    for lifecycle in [
        ClientLifecycleMode::Initialize,
        ClientLifecycleMode::Discover {
            preferred_versions: vec![ProtocolVersion::V_2026_07_28],
        },
    ] {
        verify_http_skills_with_lifecycle(endpoint, expected_uri, lifecycle, false, directory_read)
            .await;
    }
}

async fn verify_http_skills_with_lifecycle(
    endpoint: &str,
    expected_uri: &str,
    lifecycle: ClientLifecycleMode,
    oauth: bool,
    directory_read: bool,
) {
    drop(rustls::crypto::ring::default_provider().install_default());
    let mut config = StreamableHttpClientTransportConfig::with_uri(endpoint.to_owned());
    config.auth_header = Some("skills-e2e-disposable-token".into());
    let capped = BodyCappedHttpClient::new(reqwest::Client::new(), 1024 * 1024);
    let result = tokio::time::timeout(Duration::from_secs(30), async {
        let client = if oauth {
            use rmcp::transport::auth::{AuthClient, AuthorizationManager};
            let manager = AuthorizationManager::new(endpoint)
                .await
                .expect("OAuth manager");
            let worker = StreamableHttpClientWorker::new(AuthClient::new(capped, manager), config);
            ().serve_with_lifecycle(worker, lifecycle).await
        } else {
            let worker = StreamableHttpClientWorker::new(capped, config);
            ().serve_with_lifecycle(worker, lifecycle).await
        }
        .expect("MCP connection");
        verify_skill_roundtrip(&client, expected_uri, directory_read).await;
        client.cancel().await.expect("client shutdown");
    })
    .await;
    result.expect("Skills round trip deadline");
}

#[tokio::test]
async fn skills_oauth_wrapped_http_client_preserves_native_results() {
    let server = live_labby::LiveLabbyBuilder::new()
        .env("LABBY_MCP_HTTP_TOKEN", "skills-e2e-disposable-token")
        .start()
        .await
        .expect("isolated Labby starts");
    verify_http_skills_with_lifecycle(
        &format!("{}/mcp", server.connection().base_url),
        "skill://labby/using-labby/SKILL.md",
        ClientLifecycleMode::Initialize,
        true,
        true,
    )
    .await;
    let cleanup = server.finish().await;
    assert!(cleanup.is_clean(), "owned server cleanup: {cleanup:?}");
}

/// A rejected listing cursor tells the client to restart the listing.
fn assert_invalid_cursor(error: &rmcp::service::ServiceError) {
    let rmcp::service::ServiceError::McpError(error) = error else {
        panic!("expected a JSON-RPC error: {error:?}");
    };
    assert_eq!(error.code, rmcp::model::ErrorCode::INVALID_PARAMS);
    let data = error.data.as_ref().expect("structured cursor error");
    assert_eq!(data["kind"], "invalid_cursor", "{data}");
    assert_eq!(data["recovery"]["action"], "rediscover", "{data}");
    assert_eq!(data["recovery"]["same_arguments"], "never", "{data}");
}

async fn verify_skill_roundtrip(
    client: &rmcp::service::Peer<rmcp::RoleClient>,
    expected_uri: &str,
    directory_read: bool,
) {
    let server = client.peer_info().expect("Skills discover response");
    let instructions = server.instructions.as_deref().unwrap_or_default();
    assert!(
        instructions.contains("io.modelcontextprotocol/skills")
            && instructions.contains("skills/list")
            && instructions.contains("skills/get"),
        "Skills extension must be explicitly advertised before use: {instructions:?}"
    );
    let list: SkillsListResult = client.list_skills(None).await.expect("native skills/list");
    let skill = list
        .skills
        .iter()
        .find(|skill| skill.uri == expected_uri)
        .unwrap_or_else(|| panic!("expected {expected_uri} in {list:?}"));
    let get: SkillsGetResult = client
        .get_skill(GetSkillRequestParams::new(skill.uri.clone()))
        .await
        .expect("native skills/get");
    assert_eq!(get.skill.uri, skill.uri);

    assert_eq!(
        server.capabilities.supports_directory_read(),
        directory_read,
        "directory support must follow the fixture's configured namespaces"
    );
    let directory_uri = expected_uri.rsplit_once('/').expect("manifest parent").0;
    if directory_read {
        let directory = client
            .read_resource_directory(rmcp::model::ReadResourceDirectoryRequestParams::new(
                directory_uri,
            ))
            .await
            .expect("native directory read through the wire");
        assert!(
            directory
                .resources
                .iter()
                .any(|resource| resource.uri == expected_uri)
        );
        let mut params = rmcp::model::ReadResourceDirectoryRequestParams::new(directory_uri);
        params.cursor = Some("not-a-valid-directory-cursor".into());
        let invalid_cursor = client
            .read_resource_directory(params)
            .await
            .expect_err("unissued directory cursor must be rejected");
        assert_invalid_cursor(&invalid_cursor);
    } else {
        let denial = client
            .send_request(rmcp::model::ClientRequest::ReadResourceDirectoryRequest(
                rmcp::model::ReadResourceDirectoryRequest::new(
                    rmcp::model::ReadResourceDirectoryRequestParams::new(directory_uri),
                ),
            ))
            .await
            .expect_err("a disabled directory RPC must be denied even if called directly");
        assert!(
            matches!(denial, rmcp::service::ServiceError::McpError(ref error)
                if error.code == rmcp::model::ErrorCode::METHOD_NOT_FOUND),
            "{denial:?}"
        );
    }
    let read = client
        .read_resource(ReadResourceRequestParams::new(skill.uri.clone()))
        .await
        .expect("manifest-bound SKILL.md read");
    let [rmcp::model::ResourceContents::TextResourceContents { text, uri, .. }] =
        read.contents.as_slice()
    else {
        panic!("SKILL.md must return exactly one text resource");
    };
    assert_eq!(uri, expected_uri);
    assert!(text.contains("name: using-labby"));
    let rmcp::model::SkillResources::Files(manifest) = &get.skill.resources else {
        panic!("stable manifest");
    };
    let file = manifest
        .iter()
        .find(|file| file.uri == expected_uri)
        .expect("entrypoint binding");
    use sha2::{Digest as _, Sha256};
    assert_eq!(
        file.digest,
        format!("sha256:{}", hex::encode(Sha256::digest(text.as_bytes())))
    );
    assert_eq!(file.size, text.len() as u64);
    for file in manifest.iter().filter(|file| file.uri != expected_uri) {
        let read = client
            .read_resource(ReadResourceRequestParams::new(file.uri.clone()))
            .await
            .expect("supporting manifest resource read");
        let [content] = read.contents.as_slice() else {
            panic!("each manifest file must return exactly one resource");
        };
        let (uri, bytes) = match content {
            rmcp::model::ResourceContents::TextResourceContents { uri, text, .. } => {
                (uri, text.as_bytes().to_vec())
            }
            rmcp::model::ResourceContents::BlobResourceContents { uri, blob, .. } => {
                use base64::Engine as _;
                (
                    uri,
                    base64::engine::general_purpose::STANDARD
                        .decode(blob)
                        .expect("valid resource base64"),
                )
            }
            _ => panic!("unsupported manifest resource representation"),
        };
        assert_eq!(uri, &file.uri);
        assert_eq!(file.size, bytes.len() as u64);
        assert_eq!(
            file.digest,
            format!("sha256:{}", hex::encode(Sha256::digest(&bytes)))
        );
    }
    let unknown = client
        .get_skill(GetSkillRequestParams::new("skill://labby/missing/SKILL.md"))
        .await
        .expect_err("unknown skill must be rejected");
    assert!(
        matches!(unknown, rmcp::service::ServiceError::McpError(error)
            if error.code == rmcp::model::ErrorCode::INVALID_PARAMS)
    );
    let invalid_cursor = client
        .list_skills(pagination(Some(("not-a-valid-skills-cursor").into())))
        .await
        .expect_err("hostile Skills cursor must be rejected");
    assert_invalid_cursor(&invalid_cursor);
}

#[tokio::test]
async fn skills_stdio_server_list_get_and_read() {
    for lifecycle in [
        ClientLifecycleMode::Initialize,
        ClientLifecycleMode::Discover {
            preferred_versions: vec![ProtocolVersion::V_2026_07_28],
        },
    ] {
        let home = tempfile::tempdir().expect("isolated home");
        let mut command = live_labby::isolated_command(home.path());
        command.arg("mcp");
        let transport =
            rmcp::transport::TokioChildProcess::new(tokio::process::Command::from(command))
                .expect("stdio transport");
        tokio::time::timeout(Duration::from_secs(30), async {
            let client =
                ().serve_with_lifecycle(transport, lifecycle)
                    .await
                    .expect("stdio initialize");
            verify_skill_roundtrip(&client, "skill://labby/using-labby/SKILL.md", true).await;
            client.cancel().await.expect("stdio shutdown");
        })
        .await
        .expect("stdio Skills deadline");
    }
}

#[tokio::test]
async fn skills_http_server_list_get_and_read_through_production_client() {
    let server = live_labby::LiveLabbyBuilder::new()
        .env("LABBY_MCP_HTTP_TOKEN", "skills-e2e-disposable-token")
        .start()
        .await
        .expect("isolated Labby starts");
    verify_http_skills(
        &format!("{}/mcp", server.connection().base_url),
        "skill://labby/using-labby/SKILL.md",
        true,
    )
    .await;
    let cleanup = server.finish().await;
    assert!(cleanup.is_clean(), "owned server cleanup: {cleanup:?}");
}

#[tokio::test]
async fn skills_stdio_bridge_list_get_and_directory_read() {
    const TOKEN: &str = "skills-bridge-disposable-token";
    let server = live_labby::LiveLabbyBuilder::new()
        .env("LABBY_MCP_HTTP_TOKEN", TOKEN)
        .start()
        .await
        .expect("isolated daemon starts");
    for lifecycle in [
        ClientLifecycleMode::Initialize,
        ClientLifecycleMode::Discover {
            preferred_versions: vec![ProtocolVersion::V_2026_07_28],
        },
    ] {
        let mut command = live_labby::isolated_command(server.root());
        command
            .arg("mcp")
            .env("LABBY_HOME", server.root().join("labby-home"))
            .env("LABBY_AUTH_MODE", "bearer")
            .env("LABBY_SERVER_URL", &server.connection().base_url)
            .env("LABBY_MCP_HTTP_TOKEN", TOKEN);
        let transport =
            rmcp::transport::TokioChildProcess::new(tokio::process::Command::from(command))
                .expect("stdio bridge process");
        tokio::time::timeout(Duration::from_secs(30), async {
            let client =
                ().serve_with_lifecycle(transport, lifecycle)
                    .await
                    .expect("canonical daemon bridge");
            // The daemon owns the same installation lock, so standalone fallback
            // cannot make this round trip pass.
            verify_skill_roundtrip(&client, "skill://labby/using-labby/SKILL.md", true).await;
            client.cancel().await.expect("bridge shutdown");
        })
        .await
        .expect("bridge Skills deadline");
    }
    let cleanup = server.finish().await;
    assert!(cleanup.is_clean(), "owned daemon cleanup: {cleanup:?}");
}

#[tokio::test]
async fn skills_http_list_cursor_reads_second_page_on_same_session() {
    drop(rustls::crypto::ring::default_provider().install_default());
    let parent = std::env::temp_dir().join("labby-live-e2e");
    std::fs::create_dir_all(&parent).expect("test root parent");
    let root = tempfile::Builder::new()
        .prefix("skills-pagination-")
        .tempdir_in(parent)
        .expect("test root");
    let skills = root.path().join("labby-home/skills");
    for index in 0..129 {
        let name = format!("page-{index:03}");
        let directory = skills.join(&name);
        std::fs::create_dir_all(&directory).expect("skill directory");
        std::fs::write(
            directory.join("SKILL.md"),
            format!(
                "---\nname: {name}\ndescription: Pagination fixture {index}\n---\n\nRead only.\n"
            ),
        )
        .expect("skill manifest");
    }

    let server = live_labby::LiveLabbyBuilder::new()
        .existing_root(root.path())
        .env("LABBY_MCP_HTTP_TOKEN", "skills-e2e-disposable-token")
        .start()
        .await
        .expect("isolated Labby starts");
    let mut config = StreamableHttpClientTransportConfig::with_uri(format!(
        "{}/mcp",
        server.connection().base_url
    ));
    config.auth_header = Some("skills-e2e-disposable-token".into());
    let worker = StreamableHttpClientWorker::new(
        BodyCappedHttpClient::new(reqwest::Client::new(), 1024 * 1024),
        config,
    );
    tokio::time::timeout(Duration::from_secs(30), async {
        let client =
            ().serve_with_lifecycle(worker, ClientLifecycleMode::Initialize)
                .await
                .expect("MCP connection");
        let first: SkillsListResult = client.list_skills(None).await.expect("first page");
        assert_eq!(first.skills.len(), 128);
        let cursor = first.next_cursor.expect("second page cursor");
        let second: SkillsListResult = client
            .list_skills(pagination(Some(cursor)))
            .await
            .expect("second page on same session");
        assert_ne!(second.skills, Vec::<rmcp::model::Skill>::new());
        assert!(second.next_cursor.is_none());
        let first_uris = first
            .skills
            .iter()
            .map(|skill| skill.uri.as_str())
            .collect::<std::collections::HashSet<_>>();
        assert!(
            second
                .skills
                .iter()
                .all(|skill| !first_uris.contains(skill.uri.as_str()))
        );
        client.cancel().await.expect("client shutdown");
    })
    .await
    .expect("pagination deadline");
    let cleanup = server.finish().await;
    assert!(cleanup.is_clean(), "owned server cleanup: {cleanup:?}");
}

#[tokio::test]
async fn skills_http_federated_cursor_rejects_changed_catalog_on_same_session() {
    drop(rustls::crypto::ring::default_provider().install_default());
    let parent = std::env::temp_dir().join("labby-live-e2e");
    std::fs::create_dir_all(&parent).expect("test root parent");
    let leaf_root = tempfile::Builder::new()
        .prefix("skills-federated-pagination-")
        .tempdir_in(parent)
        .expect("leaf root");
    let skills = leaf_root.path().join("labby-home/skills");
    for index in 0..129 {
        let name = format!("federated-{index:03}");
        let directory = skills.join(&name);
        std::fs::create_dir_all(&directory).expect("skill directory");
        std::fs::write(
            directory.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Fixture {index}\n---\n\nRead only.\n"),
        )
        .expect("skill manifest");
    }
    let leaf = live_labby::LiveLabbyBuilder::new()
        .existing_root(leaf_root.path())
        .env("LABBY_MCP_HTTP_TOKEN", "skills-e2e-disposable-token")
        .start()
        .await
        .expect("first leaf starts");
    let second_root = tempfile::Builder::new()
        .prefix("skills-federated-replacement-")
        .tempdir_in(std::env::temp_dir().join("labby-live-e2e"))
        .expect("second leaf root");
    let second_skills = second_root.path().join("labby-home/skills");
    for index in 0..129 {
        let name = format!("replacement-{index:03}");
        let directory = second_skills.join(&name);
        std::fs::create_dir_all(&directory).expect("second skill directory");
        std::fs::write(
            directory.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Replacement {index}\n---\n\nRead only.\n"),
        )
        .expect("second skill manifest");
    }
    let second_leaf = live_labby::LiveLabbyBuilder::new()
        .existing_root(second_root.path())
        .env("LABBY_MCP_HTTP_TOKEN", "skills-e2e-disposable-token")
        .start()
        .await
        .expect("second leaf starts");
    let config = |url: &str| {
        format!(
            "[code_mode]\nenabled = false\n[[upstream]]\nname = \"skills-leaf\"\nenabled = true\nurl = \"{url}/mcp\"\nbearer_token_env = \"SKILLS_E2E_LEAF_TOKEN\"\nproxy_skills = true\n"
        )
    };
    let gateway = live_labby::LiveLabbyBuilder::new()
        .env("LABBY_MCP_HTTP_TOKEN", "skills-e2e-disposable-token")
        .env("LABBY_E2E_BOOTSTRAP_STATIC_OWNER", "1")
        .env("SKILLS_E2E_LEAF_TOKEN", "skills-e2e-disposable-token")
        .config(config(&leaf.connection().base_url))
        .start()
        .await
        .expect("gateway starts");
    let mut transport = StreamableHttpClientTransportConfig::with_uri(format!(
        "{}/mcp",
        gateway.connection().base_url
    ));
    transport.auth_header = Some("skills-e2e-disposable-token".into());
    let worker = StreamableHttpClientWorker::new(
        BodyCappedHttpClient::new(reqwest::Client::new(), 1024 * 1024),
        transport,
    );
    tokio::time::timeout(Duration::from_secs(30), async {
        let client =
            ().serve_with_lifecycle(worker, ClientLifecycleMode::Initialize)
                .await
                .expect("MCP connection");
        let first: SkillsListResult = client
            .list_skills(pagination(None))
            .await
            .expect("first page");
        assert_eq!(first.skills.len(), 128);
        let cursor = first.next_cursor.expect("federated second-page cursor");
        let second: SkillsListResult = client
            .list_skills(pagination(Some(cursor.clone())))
            .await
            .expect("stable federated second page");
        assert!(
            second
                .skills
                .iter()
                .any(|skill| skill.uri.starts_with("skill://skills-leaf/"))
        );

        std::fs::write(
            gateway.root().join("labby-home/config.toml"),
            config(&second_leaf.connection().base_url),
        )
        .expect("replace isolated gateway upstream");
        let reload = client
            .call_tool(
                CallToolRequestParams::new("gateway").with_arguments(
                    json!({ "action": "gateway.reload", "params": {} })
                        .as_object()
                        .expect("reload params")
                        .clone(),
                ),
            )
            .await
            .expect("gateway reload");
        assert_ne!(reload.is_error, Some(true), "gateway reload: {reload:?}");
        let changed: SkillsListResult = client
            .list_skills(pagination(None))
            .await
            .expect("changed first page");
        let changed_cursor = changed.next_cursor.expect("replacement second-page cursor");
        assert_eq!(
            cursor.split(':').nth(1),
            changed_cursor.split(':').nth(1),
            "first-party generation must stay fixed across upstream replacement"
        );
        assert_ne!(
            cursor, changed_cursor,
            "federated catalog must change the cursor"
        );
        let stale = client
            .list_skills(pagination(Some(cursor)))
            .await
            .expect_err("old federated cursor must be stale");
        assert_invalid_cursor(&stale);
        client.cancel().await.expect("client shutdown");
    })
    .await
    .expect("federated pagination deadline");
    for (name, server) in [
        ("gateway", gateway),
        ("second leaf", second_leaf),
        ("first leaf", leaf),
    ] {
        let cleanup = server.finish().await;
        assert!(cleanup.is_clean(), "{name} cleanup: {cleanup:?}");
    }
}

#[tokio::test]
async fn skills_http_gateway_federates_a_real_labby_server() {
    let leaf = live_labby::LiveLabbyBuilder::new()
        .env("LABBY_MCP_HTTP_TOKEN", "skills-e2e-disposable-token")
        .start()
        .await
        .expect("leaf Labby starts");
    let config = format!(
        r#"
[[upstream]]
name = "skills-leaf"
enabled = true
url = "{}/mcp"
bearer_token_env = "SKILLS_E2E_LEAF_TOKEN"
proxy_skills = true
"#,
        leaf.connection().base_url
    );
    let gateway = live_labby::LiveLabbyBuilder::new()
        .env("LABBY_MCP_HTTP_TOKEN", "skills-e2e-disposable-token")
        .env("SKILLS_E2E_LEAF_TOKEN", "skills-e2e-disposable-token")
        .config(config)
        .start()
        .await
        .expect("gateway Labby starts");
    verify_http_skills(
        &format!("{}/mcp", gateway.connection().base_url),
        "skill://skills-leaf/skill/labby/using-labby/SKILL.md",
        false,
    )
    .await;
    let gateway_cleanup = gateway.finish().await;
    let leaf_cleanup = leaf.finish().await;
    assert!(
        gateway_cleanup.is_clean(),
        "gateway cleanup: {gateway_cleanup:?}"
    );
    assert!(leaf_cleanup.is_clean(), "leaf cleanup: {leaf_cleanup:?}");
}

#[tokio::test]
#[cfg(unix)]
async fn skills_gateway_federates_a_stdio_labby_server() {
    let home = tempfile::tempdir().expect("isolated stdio home");
    std::fs::create_dir(home.path().join("tmp")).expect("stdio temporary directory");
    let command = live_labby::isolated_command(home.path());
    // Upstream config intentionally forbids HOME/LABBY_* overrides. This
    // disposable gateway explicitly trusts one launcher to give the leaf its
    // own installation and prevent attachment to an operator's running daemon.
    let mut args = vec!["-i".to_owned()];
    args.extend(command.get_envs().filter_map(|(key, value)| {
        value.map(|value| format!("{}={}", key.to_string_lossy(), value.to_string_lossy()))
    }));
    args.push(command.get_program().to_string_lossy().into_owned());
    args.push("mcp".to_owned());
    let config = format!(
        "[gateway]\nextra_stdio_commands = [\"/usr/bin/env\"]\n[[upstream]]\nname = \"skills-stdio\"\ncommand = \"/usr/bin/env\"\nargs = {}\nproxy_skills = true\n",
        serde_json::to_string(&args).expect("isolated command arguments"),
    );
    let gateway = live_labby::LiveLabbyBuilder::new()
        .env("LABBY_MCP_HTTP_TOKEN", "skills-e2e-disposable-token")
        .config(config)
        .start()
        .await
        .expect("stdio gateway starts");
    verify_http_skills(
        &format!("{}/mcp", gateway.connection().base_url),
        "skill://skills-stdio/skill/labby/using-labby/SKILL.md",
        false,
    )
    .await;
    let cleanup = gateway.finish().await;
    assert!(cleanup.is_clean(), "stdio gateway cleanup: {cleanup:?}");
}

#[tokio::test]
async fn skills_gateway_trust_policy_blocks_listing_get_and_resource_reads() {
    let leaf = live_labby::LiveLabbyBuilder::new()
        .env("LABBY_MCP_HTTP_TOKEN", "skills-e2e-disposable-token")
        .start()
        .await
        .expect("leaf starts");
    for (policy, directory_read) in [
        ("proxy_skills = false", true),
        ("proxy_skills = true\nexpose_skills = []", false),
        (
            "proxy_skills = true\nexpose_skills = [\"not-using-labby\"]",
            false,
        ),
    ] {
        let config = format!(
            "[[upstream]]\nname = \"skills-leaf\"\nurl = \"{}/mcp\"\nbearer_token_env = \"SKILLS_E2E_LEAF_TOKEN\"\n{policy}\n",
            leaf.connection().base_url,
        );
        let gateway = live_labby::LiveLabbyBuilder::new()
            .env("LABBY_MCP_HTTP_TOKEN", "skills-e2e-disposable-token")
            .env("SKILLS_E2E_LEAF_TOKEN", "skills-e2e-disposable-token")
            .config(config)
            .start()
            .await
            .expect("policy gateway starts");
        let endpoint = format!("{}/mcp", gateway.connection().base_url);
        let mut config = StreamableHttpClientTransportConfig::with_uri(endpoint);
        config.auth_header = Some("skills-e2e-disposable-token".into());
        let worker = StreamableHttpClientWorker::new(
            BodyCappedHttpClient::new(reqwest::Client::new(), 1024 * 1024),
            config,
        );
        tokio::time::timeout(Duration::from_secs(30), async {
            let client =
                ().serve_with_lifecycle(worker, ClientLifecycleMode::Initialize)
                    .await
                    .expect("policy connection");
            let list: SkillsListResult = client.list_skills(None).await.expect("policy list");
            assert!(
                list.skills
                    .iter()
                    .all(|skill| !skill.uri.starts_with("skill://skills-leaf/")),
                "hidden upstream leaked under {policy}: {list:?}"
            );
            // Prove the server remains functional; absence must not be caused
            // by a broken transport or a wholly empty Skills catalog.
            verify_skill_roundtrip(
                &client,
                "skill://labby/using-labby/SKILL.md",
                directory_read,
            )
            .await;
            let uri = "skill://skills-leaf/skill/labby/using-labby/SKILL.md";
            let get = client
                .get_skill(GetSkillRequestParams::new(uri))
                .await
                .expect_err("hidden skill cannot be fetched directly");
            assert!(
                matches!(get, rmcp::service::ServiceError::McpError(_)),
                "expected protocol rejection under {policy}: {get:?}"
            );
            let read = client
                .read_resource(ReadResourceRequestParams::new(uri))
                .await
                .expect_err("hidden skill content cannot bypass policy through resources/read");
            assert!(
                matches!(read, rmcp::service::ServiceError::McpError(_)),
                "expected protocol rejection under {policy}: {read:?}"
            );
            client.cancel().await.expect("policy client shutdown");
        })
        .await
        .expect("policy deadline");
        let cleanup = gateway.finish().await;
        assert!(cleanup.is_clean(), "policy gateway cleanup: {cleanup:?}");
    }
    let cleanup = leaf.finish().await;
    assert!(cleanup.is_clean(), "policy leaf cleanup: {cleanup:?}");
}
