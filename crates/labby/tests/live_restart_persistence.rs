#![allow(clippy::panic, dead_code)]

#[cfg(target_os = "linux")]
#[path = "support/action_matrix.rs"]
mod action_matrix;
#[cfg(target_os = "linux")]
#[path = "support/action_scenarios.rs"]
mod action_scenarios;
#[path = "support/evidence.rs"]
mod evidence;
#[path = "support/live_identity.rs"]
mod live_identity;
#[path = "support/live_labby.rs"]
mod live_labby;
#[path = "support/state_snapshot.rs"]
mod state_snapshot;

mod support {
    pub(crate) use crate::live_labby::{
        CleanupResult, LiveLabbyBuilder, LiveLabbyGuard, isolated_command,
    };
}

use reqwest::StatusCode;
#[cfg(target_os = "linux")]
use serde_json::Value;
use state_snapshot::{NarrowStorageObservation, OwnedProcessObservation, PERSISTENCE_CONTRACT};

#[test]
fn restart_suite_locks_the_complete_persistence_contract() {
    assert_eq!(PERSISTENCE_CONTRACT.len(), 11);
}

#[tokio::test]
async fn cold_start_and_repeated_restart_preserve_durable_identity_and_replace_process_state() {
    let mut identity = live_identity::LiveIdentity::bootstrap("parity-restart-subject")
        .await
        .expect("cold public bootstrap");
    let root = identity.root().to_path_buf();
    let original_base = identity.base().to_owned();
    let durable_before =
        NarrowStorageObservation::read(&root.join("labby-home"), &["config.toml", "access.sqlite"])
            .unwrap();
    let first = OwnedProcessObservation::read(&root).unwrap();
    assert_eq!(identity.introspect().await.unwrap().0, StatusCode::OK);
    assert_eq!(
        identity.protected_mcp_initialize().await.unwrap(),
        StatusCode::OK
    );

    identity.restart().await.expect("first staged restart");
    let second = OwnedProcessObservation::read(&root).unwrap();
    second.assert_restarted_from(&first);
    assert_eq!(identity.base(), original_base);
    assert_eq!(identity.introspect().await.unwrap().0, StatusCode::OK);
    assert_eq!(
        NarrowStorageObservation::read(&root.join("labby-home"), &["config.toml", "access.sqlite"])
            .unwrap(),
        durable_before
    );

    identity.restart().await.expect("repeated restart");
    let third = OwnedProcessObservation::read(&root).unwrap();
    third.assert_restarted_from(&second);
    assert_eq!(identity.introspect().await.unwrap().0, StatusCode::OK);
    assert_eq!(
        identity.protected_mcp_initialize().await.unwrap(),
        StatusCode::OK,
        "allowed upstream disappeared after repeated restart"
    );

    let cleanup = identity.cleanup().await.expect("journaled cleanup");
    assert!(cleanup.is_clean(), "cleanup: {:?}", cleanup.failures);
    assert!(!root.exists(), "owned installation survived cleanup");
}

#[tokio::test]
async fn staged_protected_route_change_is_not_half_published_before_restart() {
    let mut identity = live_identity::LiveIdentity::bootstrap("staged-route-subject")
        .await
        .expect("bootstrap");
    assert_eq!(
        identity.protected_mcp_initialize().await.unwrap(),
        StatusCode::OK
    );
    let before = OwnedProcessObservation::read(identity.root()).unwrap();
    let disabled =
        live_identity::policy(&["lab:read"]).replace("enabled = true", "enabled = false");
    std::fs::write(identity.root().join("labby-home/config.toml"), disabled).unwrap();

    assert_eq!(
        identity.protected_mcp_initialize().await.unwrap(),
        StatusCode::OK,
        "desired config leaked into the running route collection"
    );
    assert_eq!(
        OwnedProcessObservation::read(identity.root()).unwrap(),
        before
    );

    identity.restart().await.expect("activate staged revision");
    OwnedProcessObservation::read(identity.root())
        .unwrap()
        .assert_restarted_from(&before);
    assert_eq!(
        identity.protected_mcp_initialize().await.unwrap(),
        StatusCode::NOT_FOUND,
        "disabled desired route remained mounted after restart"
    );
    let cleanup = identity.cleanup().await.expect("cleanup");
    assert!(cleanup.is_clean(), "cleanup: {:?}", cleanup.failures);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn file_stash_round_trips_across_two_principals_and_restart() {
    use base64::Engine as _;
    use sha2::{Digest as _, Sha256};

    let mut identity = live_identity::LiveIdentity::bootstrap_with_policy_and_scopes(
        "stash-live-owner",
        &live_identity::stash_policy(&["lab:read", "lab:admin"]),
        &["lab:read", "lab:admin"],
    )
    .await
    .expect("bootstrap owner");
    identity
        .provision_stash_recipient("stash-live-recipient", "Stash recipient")
        .await
        .expect("provision recipient through live identity fixture");

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let bytes = b"real daemon stash bytes\n";
    let upload: Value = client
        .post(format!("{}/v1/stash/uploads", identity.base()))
        .bearer_auth(identity.credential_for_request())
        .header("x-labby-stash-filename", "journey.txt")
        .body(bytes.as_slice())
        .send()
        .await
        .expect("upload request")
        .error_for_status()
        .expect("upload status")
        .json()
        .await
        .expect("upload response");
    let file_id = upload["file_id"].as_str().expect("file id").to_owned();
    assert_eq!(upload["uri"], format!("stash://me/files/{file_id}"));

    let owner_list: Value = client
        .get(format!("{}/v1/stash", identity.base()))
        .bearer_auth(identity.credential_for_request())
        .send()
        .await
        .expect("owner list")
        .error_for_status()
        .expect("owner list status")
        .json()
        .await
        .expect("owner list body");
    assert_eq!(owner_list["files"][0]["file_id"], file_id);
    assert_eq!(owner_list["files"][0]["owned"], true);

    let owner_search: Value = client
        .get(format!("{}/v1/stash?query=JOURNEY", identity.base()))
        .bearer_auth(identity.credential_for_request())
        .send()
        .await
        .expect("owner search")
        .error_for_status()
        .expect("owner search status")
        .json()
        .await
        .expect("owner search body");
    assert_eq!(owner_search["files"][0]["file_id"], file_id);

    let owner_metadata: Value = client
        .get(format!("{}/v1/stash/files/{file_id}", identity.base()))
        .bearer_auth(identity.credential_for_request())
        .send()
        .await
        .expect("owner metadata")
        .error_for_status()
        .expect("owner metadata status")
        .json()
        .await
        .expect("owner metadata body");
    assert_eq!(owner_metadata["file_id"], file_id);
    assert_eq!(owner_metadata["owned"], true);

    let grant: Value = client
        .post(format!(
            "{}/v1/stash/files/{file_id}/grants",
            identity.base()
        ))
        .bearer_auth(identity.credential_for_request())
        .json(&serde_json::json!({"grantee_principal_id":"stash-live-recipient"}))
        .send()
        .await
        .expect("grant request")
        .error_for_status()
        .expect("grant status")
        .json()
        .await
        .expect("grant response");
    let grant_id = grant["grant_id"].as_str().expect("grant id").to_owned();

    let grants: Value = client
        .get(format!(
            "{}/v1/stash/files/{file_id}/grants",
            identity.base()
        ))
        .bearer_auth(identity.credential_for_request())
        .send()
        .await
        .expect("grant list")
        .error_for_status()
        .expect("grant list status")
        .json()
        .await
        .expect("grant list body");
    assert_eq!(grants["grants"][0]["grant_id"], grant_id);
    assert_eq!(
        grants["grants"][0]["grantee_principal_id"],
        "stash-live-recipient"
    );

    let owner_stats: Value = client
        .get(format!("{}/v1/stash/stats", identity.base()))
        .bearer_auth(identity.credential_for_request())
        .send()
        .await
        .expect("owner stats")
        .error_for_status()
        .expect("owner stats status")
        .json()
        .await
        .expect("owner stats body");
    assert_eq!(owner_stats["owned_file_count"], 1);
    assert_eq!(owner_stats["owned_shared_file_count"], 1);
    assert_eq!(owner_stats["owned_committed_bytes"], bytes.len());

    let mcp_headers = |request: reqwest::RequestBuilder| {
        request
            .bearer_auth(identity.credential_for_request())
            .header("accept", "application/json, text/event-stream")
            .header("content-type", "application/json")
    };
    let initialized = mcp_headers(identity.protected_mcp_post(&client))
        .json(&serde_json::json!({
            "jsonrpc":"2.0", "id":1, "method":"initialize",
            "params":{"protocolVersion":"2026-07-28","capabilities":{},"clientInfo":{"name":"stash-live","version":"1"}}
        }))
        .send()
        .await
        .expect("MCP initialize");
    assert_eq!(initialized.status(), StatusCode::OK);
    let mcp_read: Value = mcp_headers(identity.protected_mcp_post(&client))
        .json(&serde_json::json!({
            "jsonrpc":"2.0", "id":2, "method":"resources/read",
            "params":{"uri":format!("stash://me/files/{file_id}")}
        }))
        .send()
        .await
        .expect("MCP resource read")
        .error_for_status()
        .expect("MCP resource status")
        .json()
        .await
        .expect("MCP resource response");
    let encoded = mcp_read["result"]["contents"][0]["blob"]
        .as_str()
        .expect("MCP blob");
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .expect("MCP base64");
    assert_eq!(Sha256::digest(&decoded), Sha256::digest(bytes));

    let recipient_download = client
        .get(format!(
            "{}/v1/stash/files/{file_id}/content",
            identity.base()
        ))
        .bearer_auth(identity.static_token_for_request())
        .send()
        .await
        .expect("recipient download")
        .error_for_status()
        .expect("recipient authorization")
        .bytes()
        .await
        .expect("download bytes");
    assert_eq!(Sha256::digest(&recipient_download), Sha256::digest(bytes));

    let recipient_list: Value = client
        .get(format!("{}/v1/stash", identity.base()))
        .bearer_auth(identity.static_token_for_request())
        .send()
        .await
        .expect("recipient list")
        .error_for_status()
        .expect("recipient list status")
        .json()
        .await
        .expect("recipient list body");
    assert_eq!(recipient_list["files"][0]["file_id"], file_id);
    assert_eq!(recipient_list["files"][0]["owned"], false);
    let owner_ref = recipient_list["files"][0]["owner_ref"]
        .as_str()
        .expect("owner_ref")
        .to_owned();
    assert_eq!(owner_ref.len(), 32);
    let recipient_stats: Value = client
        .get(format!("{}/v1/stash/stats", identity.base()))
        .bearer_auth(identity.static_token_for_request())
        .send()
        .await
        .expect("recipient stats")
        .error_for_status()
        .expect("recipient stats status")
        .json()
        .await
        .expect("recipient stats body");
    assert_eq!(recipient_stats["owned_file_count"], 0);
    assert_eq!(recipient_stats["owned_committed_bytes"], 0);
    assert_eq!(
        client
            .delete(format!("{}/v1/stash/files/{file_id}", identity.base()))
            .bearer_auth(identity.static_token_for_request())
            .send()
            .await
            .expect("recipient owner-only delete")
            .status(),
        StatusCode::NOT_FOUND
    );

    identity
        .restart()
        .await
        .expect("restart with persisted stash");
    let persisted = client
        .get(format!(
            "{}/v1/stash/files/{file_id}/content",
            identity.base()
        ))
        .bearer_auth(identity.static_token_for_request())
        .send()
        .await
        .expect("post-restart download")
        .error_for_status()
        .expect("post-restart authorization")
        .bytes()
        .await
        .expect("post-restart bytes");
    assert_eq!(Sha256::digest(&persisted), Sha256::digest(bytes));
    let relisted: Value = client
        .get(format!("{}/v1/stash", identity.base()))
        .bearer_auth(identity.static_token_for_request())
        .send()
        .await
        .expect("post-restart list")
        .error_for_status()
        .expect("post-restart list status")
        .json()
        .await
        .expect("post-restart list body");
    assert_eq!(relisted["files"][0]["owner_ref"], owner_ref);

    assert_eq!(
        client
            .delete(format!(
                "{}/v1/stash/files/{file_id}/grants/{grant_id}",
                identity.base()
            ))
            .bearer_auth(identity.credential_for_request())
            .send()
            .await
            .expect("revoke")
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        client
            .get(format!(
                "{}/v1/stash/files/{file_id}/content",
                identity.base()
            ))
            .bearer_auth(identity.static_token_for_request())
            .send()
            .await
            .expect("revoked read")
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        client
            .delete(format!("{}/v1/stash/files/{file_id}", identity.base()))
            .bearer_auth(identity.credential_for_request())
            .send()
            .await
            .expect("delete")
            .status(),
        StatusCode::NO_CONTENT
    );
    let stats: Value = client
        .get(format!("{}/v1/stash/stats", identity.base()))
        .bearer_auth(identity.credential_for_request())
        .send()
        .await
        .expect("stats")
        .error_for_status()
        .expect("stats status")
        .json()
        .await
        .expect("stats body");
    assert_eq!(stats["owned_file_count"], 0);
    assert_eq!(stats["owned_committed_bytes"], 0);

    let root = identity.root().to_path_buf();
    let cleanup = identity.cleanup().await.expect("cleanup");
    assert!(cleanup.is_clean(), "cleanup: {:?}", cleanup.failures);
    assert!(!root.exists(), "owned installation survived cleanup");
}

/// The static token owns these documents: Code Mode at the main address reads
/// them, and that address takes no Project credential.
#[cfg(target_os = "linux")]
async fn provision_context_owner(identity: &live_identity::LiveIdentity) {
    identity
        .provision_stash_recipient("stash-context", "Context owner")
        .await
        .expect("provision the owner of the documents");
}

// These requests run against the real child daemon. Bind dependent actions to
// the save receipt instead of treating the matrix's placeholder IDs as success.
#[cfg(target_os = "linux")]
async fn context_api(
    client: &reqwest::Client,
    identity: &live_identity::LiveIdentity,
    action: &str,
    params: Value,
) -> Value {
    client
        .post(format!("{}/v1/stash", identity.base()))
        .bearer_auth(identity.static_token_for_request())
        .json(&serde_json::json!({"action": action, "params": params}))
        .send()
        .await
        .expect("context API request")
        .error_for_status()
        .expect("context API success")
        .json()
        .await
        .expect("context API JSON")
}

#[cfg(target_os = "linux")]
async fn context_rpc(
    client: &reqwest::Client,
    identity: &live_identity::LiveIdentity,
    method: &str,
    params: Value,
) -> Value {
    let response: Value = client
        .post(format!("{}/mcp", identity.base()))
        .bearer_auth(identity.static_token_for_request())
        .header("accept", "application/json, text/event-stream")
        .json(&serde_json::json!({"jsonrpc":"2.0", "id":1, "method":method, "params":params}))
        .send()
        .await
        .expect("context MCP request")
        .error_for_status()
        .expect("context MCP status")
        .json()
        .await
        .expect("context MCP JSON");
    assert!(response.get("error").is_none(), "MCP error: {response}");
    response["result"].clone()
}

#[cfg(target_os = "linux")]
async fn context_tool(
    client: &reqwest::Client,
    identity: &live_identity::LiveIdentity,
    action: &str,
    params: Value,
) -> Value {
    let result = context_rpc(
        client,
        identity,
        "tools/call",
        serde_json::json!({"name":"stash", "arguments":{"action":action,"params":params}}),
    )
    .await;
    assert_ne!(result["isError"], true, "Stash tool error: {result}");
    let envelope: Value = serde_json::from_str(
        result["content"][0]["text"]
            .as_str()
            .expect("Stash tool text"),
    )
    .expect("Stash tool JSON");
    assert_eq!(envelope["ok"], true, "Stash success envelope");
    envelope["data"].clone()
}

#[cfg(target_os = "linux")]
async fn assert_context_tool_visible(
    client: &reqwest::Client,
    identity: &live_identity::LiveIdentity,
) {
    let result = context_rpc(client, identity, "tools/list", serde_json::json!({})).await;
    assert!(
        result["tools"]
            .as_array()
            .expect("MCP tools")
            .iter()
            .any(|tool| tool["name"] == "codemode"),
        "context journey must use default-enabled Code Mode"
    );
    // Caller-bound Stash lives in Code Mode's `labby` namespace, and the
    // journey below still calls it directly.
    assert!(
        !result["tools"]
            .as_array()
            .expect("MCP tools")
            .iter()
            .any(|tool| tool["name"] == "stash"),
        "default Code Mode moves caller-bound Stash into the labby namespace before and after restart"
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn context_documents_keep_text_and_uri_across_surfaces_move_and_restart() {
    use action_matrix::{EvidenceLevel, Surface};
    let mut identity = live_identity::LiveIdentity::bootstrap_with_scopes(
        "stash-context-owner",
        live_identity::AUTHORITY_SCOPES,
    )
    .await
    .expect("context owner bootstrap");
    provision_context_owner(&identity).await;
    let root = identity.root().to_path_buf();
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(action_scenarios::CHILD_DEADLINE)
        .build()
        .unwrap();
    let intent = |action: &str| {
        action_matrix::intents()
            .iter()
            .find(|intent| intent.service == "stash" && intent.action == action)
            .expect("independent Stash intent")
    };
    let initialize = serde_json::json!({"protocolVersion":"2026-07-28","capabilities":{},
        "clientInfo":{"name":"stash-context-journey","version":"1"}});
    context_rpc(&client, &identity, "initialize", initialize.clone()).await;
    assert_context_tool_visible(&client, &identity).await;
    let save_params = action_scenarios::fixture_params(intent("stash.save_text"));
    let content = save_params["content"].as_str().unwrap().to_owned();
    let first = context_tool(&client, &identity, "stash.save_text", save_params.clone()).await;
    let mut second_params = save_params;
    second_params["filename"] = serde_json::json!("api-context.md");
    let second = context_api(&client, &identity, "stash.save_text", second_params).await;
    let saved = [first, second];
    let destination = "matrix/reviewed";
    for (index, file) in saved.iter().enumerate() {
        let uri = file["uri"].as_str().expect("saved URI");
        assert_eq!(
            uri,
            format!("stash://me/files/{}", file["file_id"].as_str().unwrap())
        );
        let params = serde_json::json!({"file_id":file["file_id"], "folder":destination});
        let moved = if index == 0 {
            context_tool(&client, &identity, "stash.move", params).await
        } else {
            context_api(&client, &identity, "stash.move", params).await
        };
        assert_eq!(moved["uri"], uri, "move changed the stable URI");
        assert_eq!(moved["folder"], destination);
    }
    for restart in [false, true] {
        if restart {
            identity
                .restart()
                .await
                .expect("restart with context documents");
            context_rpc(&client, &identity, "initialize", initialize.clone()).await;
            assert_context_tool_visible(&client, &identity).await;
        }
        for file in &saved {
            let params = serde_json::json!({"uri":file["uri"]});
            let api = context_api(&client, &identity, "stash.read_text", params.clone()).await;
            let mcp = context_tool(&client, &identity, "stash.read_text", params.clone()).await;
            assert_eq!(api, mcp, "API and MCP document reads differ");
            assert_eq!(api["content"], content);
            assert_eq!(api["file"]["uri"], file["uri"]);
            assert_eq!(api["file"]["folder"], destination);
            assert!(api["next_cursor"].is_null());
            let resource = context_rpc(&client, &identity, "resources/read", params).await;
            assert_eq!(resource["contents"][0]["text"], content);
            assert_eq!(resource["contents"][0]["mimeType"], "text/markdown");
            assert_eq!(resource["contents"][0]["uri"], file["uri"]);
        }
        let api = context_api(&client, &identity, "stash.folders", serde_json::json!({})).await;
        let mcp = context_tool(&client, &identity, "stash.folders", serde_json::json!({})).await;
        assert_eq!(api, mcp, "API and MCP folder listings differ");
        assert_eq!(
            api["folders"],
            serde_json::json!([{"folder":destination,"file_count":2}])
        );
    }
    let cleanup = identity.cleanup().await.expect("journaled context cleanup");
    assert!(cleanup.is_clean(), "cleanup: {:?}", cleanup.failures);
    assert!(
        !root.exists(),
        "owned context installation survived cleanup"
    );
    // Publish evidence only after the real reads, restart, and cleanup pass.
    for action in [
        "stash.save_text",
        "stash.read_text",
        "stash.folders",
        "stash.move",
    ] {
        let intent = intent(action);
        for surface in [Surface::Api, Surface::Mcp] {
            let outcome = action_scenarios::ActionOutcome {
                key: intent.key(),
                surface,
                disposition: action_scenarios::disposition(intent),
                evidence: EvidenceLevel::LiveRestartPersistence,
                owner: intent.scenario_owner,
                outcome_kind: "context_text_and_folder_persisted".into(),
                recovery: "owned_daemon_restarted".into(),
                side_effects: "two_owned_documents_verified_and_cleaned".into(),
                canary_free: cleanup.is_clean(),
            };
            assert!(outcome.satisfies_surface(intent, surface));
            outcome.record();
        }
    }
}

/// Runs the exact `curl` command a one-time link hands out, against the
/// running daemon rather than the public address that fronts it.
#[cfg(target_os = "linux")]
async fn run_link_command(
    command: &str,
    base: &str,
    directory: &std::path::Path,
) -> std::process::Output {
    tokio::process::Command::new("sh")
        .arg("-c")
        .arg(command.replace(LINK_ORIGIN, base))
        .env("NO_PROXY", "*")
        .current_dir(directory)
        .output()
        .await
        .expect("run curl")
}

#[cfg(target_os = "linux")]
const LINK_ORIGIN: &str = "https://labby.example.test";

#[cfg(target_os = "linux")]
#[tokio::test]
async fn one_time_stash_links_move_a_real_file_with_curl_alone() {
    let identity = live_identity::LiveIdentity::bootstrap_with_policy_scopes_and_env(
        "stash-link-owner",
        &live_identity::stash_policy(&["lab:read", "lab:admin"]),
        &["lab:read", "lab:admin"],
        &[("LABBY_PUBLIC_URL", LINK_ORIGIN)],
    )
    .await
    .expect("bootstrap owner");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let stash = async |action: &str, params: Value| -> Value {
        identity.protected_mcp_post(&client)
            .bearer_auth(identity.credential_for_request())
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2026-07-28")
            .header("mcp-method", "tools/call")
            .header("mcp-name", "stash")
            .json(&serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {
                    "name": "stash",
                    "arguments": {"action": action, "params": params},
                    "_meta": {
                        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                        "io.modelcontextprotocol/clientInfo": {"name": "stash-link", "version": "1"},
                        "io.modelcontextprotocol/clientCapabilities": {"elicitation": {"form": {}}}
                    }
                }
            }))
            .send()
            .await
            .expect("stash call")
            .json()
            .await
            .expect("stash response")
    };
    let data = |response: &Value| response["result"]["structuredContent"]["data"].clone();

    let directory = tempfile::tempdir().expect("link files");
    let bytes: Vec<u8> = (0..=255_u8).cycle().take(3 * 1024 * 1024 + 7).collect();
    std::fs::write(directory.path().join("FILE"), &bytes).expect("source file");

    let response = stash(
        "stash.upload_link",
        serde_json::json!({"filename": "frame grab.png", "expires_in_seconds": 3600}),
    )
    .await;
    let link = data(&response);
    let command = link["command"]
        .as_str()
        .unwrap_or_else(|| panic!("upload link: {response}"));
    let sent = run_link_command(command, identity.base(), directory.path()).await;
    assert!(sent.status.success(), "{sent:?}");
    let saved: Value = serde_json::from_slice(&sent.stdout).expect("saved file");
    let file_id = saved["file_id"].as_str().expect("file id");
    let response = stash("stash.metadata", serde_json::json!({"file_id": file_id})).await;
    let kept = data(&response);
    assert_eq!(
        kept["expires_at"].as_i64().expect("expiry"),
        kept["created_at"].as_i64().expect("creation") + 3600,
        "{response}"
    );
    let again = run_link_command(command, identity.base(), directory.path()).await;
    assert!(!again.status.success(), "a link works once: {again:?}");

    let response = stash(
        "stash.download_link",
        serde_json::json!({"file_id": file_id}),
    )
    .await;
    let link = data(&response);
    let command = link["command"]
        .as_str()
        .unwrap_or_else(|| panic!("download link: {response}"));
    let output = tempfile::tempdir().expect("download directory");
    let received = run_link_command(command, identity.base(), output.path()).await;
    assert!(received.status.success(), "{received:?}");
    let names: Vec<_> = std::fs::read_dir(output.path())
        .expect("downloaded files")
        .map(|entry| entry.expect("downloaded file").path())
        .collect();
    assert_eq!(names.len(), 1, "{names:?}");
    assert_eq!(std::fs::read(&names[0]).expect("downloaded bytes"), bytes);
    let again = run_link_command(command, identity.base(), output.path()).await;
    assert!(!again.status.success(), "a link works once: {again:?}");

    let response = stash("stash.delete", serde_json::json!({"file_id": file_id})).await;
    assert_eq!(
        response["result"]["resultType"], "input_required",
        "{response}"
    );
    assert!(
        response["result"]["inputRequests"]
            .to_string()
            .contains("frame grab.png"),
        "{response}"
    );

    let cleanup = identity.cleanup().await.expect("cleanup");
    assert!(cleanup.is_clean(), "cleanup: {:?}", cleanup.failures);
}

/// A real Code Mode run reads a picture's bytes into the script and hands the
/// picture itself to the model.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_code_mode_run_opens_stash_files_and_shows_a_picture() {
    let identity = live_identity::LiveIdentity::bootstrap_with_scopes(
        "stash-run-owner",
        live_identity::AUTHORITY_SCOPES,
    )
    .await
    .expect("run owner bootstrap");
    provision_context_owner(&identity).await;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(action_scenarios::CHILD_DEADLINE)
        .build()
        .unwrap();
    // A picture larger than the whole text budget of a run's answer.
    let mut picture = b"\x89PNG\r\n\x1a\n".to_vec();
    picture.extend((0..=255_u8).cycle().take(1_500_000));
    let picture = {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(picture)
    };
    let saved = context_api(
        &client,
        &identity,
        "stash.save_file",
        serde_json::json!({"filename": "shot.png", "folder": "triage-temp", "data": picture}),
    )
    .await;
    assert_eq!(
        saved["expires_at"].as_i64().expect("temp folder expiry"),
        saved["created_at"].as_i64().expect("creation") + 7 * 24 * 60 * 60
    );
    let code = r#"
        const file = FILE;
        const read = await codemode.readResource(file.uri);
        const saved = await callTool("labby::stash", { action: "stash.save_text", params: {
            filename: "note.md", content: "hello", saved_by: "triage" } });
        const note = await codemode.readResource((saved.data ?? saved).uri);
        const seen = await callTool("labby::stash", { action: "stash.view", params: { file_id: file.file_id } });
        const strange = await codemode.readResource("stash://me/files/01ARZ3NDEKTSV4RRFFQ69G5FAV")
            .then(() => { throw new Error("read a file that is not there"); }, error => String(error.message ?? error));
        return {
            type: read.contents[0].mimeType, length: read.contents[0].blob.length,
            note: note.contents[0].text, saver: (saved.data ?? saved).saved_by,
            seen: JSON.stringify(seen), strange,
        };
    "#
    .replace("FILE", &serde_json::json!({"uri": saved["uri"], "file_id": saved["file_id"]}).to_string());
    let result = context_rpc(
        &client,
        &identity,
        "tools/call",
        serde_json::json!({"name": "codemode", "arguments": {"code": format!("async () => {{{code}}}")}}),
    )
    .await;
    assert_ne!(result["isError"], true, "{result}");
    let content = result["content"].as_array().expect("content");
    let pictures: Vec<_> = content
        .iter()
        .filter(|block| block["type"] == "image")
        .collect();
    assert_eq!(pictures.len(), 1);
    assert_eq!(pictures[0]["mimeType"], "image/png");
    assert!(
        pictures[0]["data"] == picture.as_str(),
        "the picture arrives whole"
    );
    let text: String = content
        .iter()
        .filter_map(|block| block["text"].as_str())
        .collect();
    for expected in [
        r#""type":"image/png""#,
        &format!(r#""length":{}"#, picture.len()),
        r#""note":"hello""#,
        r#""saver":"triage""#,
        r#""strange":"#,
        "shot.png",
    ] {
        assert!(
            text.replace(": ", ":").contains(expected),
            "{expected}: {text}"
        );
    }
    assert!(text.len() < 24_576, "{}", text.len());

    let cleanup = identity.cleanup().await.expect("cleanup");
    assert!(cleanup.is_clean(), "cleanup: {:?}", cleanup.failures);
}
