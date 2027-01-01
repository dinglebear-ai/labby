//! Who owns retrievable artifacts.

use super::*;
use crate::CodeModeCallerCapabilities;
use crate::artifacts::{CodeModeArtifactWrite, write_code_mode_artifact};

#[test]
fn scoped_owners_differ_by_capability_and_access_mode() {
    let with = |can_execute: bool| CodeModeCaller::Scoped {
        host_context: Default::default(),
        sub: Some("alice".into()),
        capabilities: CodeModeCallerCapabilities {
            can_read: true,
            can_execute,
            can_use_snippets: false,
            is_admin: false,
        },
    };
    let team = ToolScope::scoped_namespaces(vec!["team".into()], vec![]);
    let full = owner(&with(true), &team).expect("owner");
    assert_ne!(
        full,
        owner(&with(false), &team).expect("owner"),
        "lab:read vs lab"
    );
    assert_ne!(
        full,
        owner(&with(true), &team.clone().read_only()).expect("owner"),
        "read-only runs own apart from full runs"
    );
    assert_eq!(full, owner(&with(true), &team).expect("owner"), "stable");
}

#[test]
fn a_shared_team_subject_owns_nothing() {
    let caller = |shared_subject: bool, is_admin: bool| CodeModeCaller::Scoped {
        host_context: crate::CodeModeHostContext {
            shared_subject,
            ..Default::default()
        },
        sub: Some("team:ops".into()),
        capabilities: CodeModeCallerCapabilities {
            can_read: true,
            can_execute: true,
            can_use_snippets: is_admin,
            is_admin,
        },
    };
    let scope = ToolScope::default();
    for is_admin in [false, true] {
        assert!(owner(&caller(false, is_admin), &scope).is_ok());
        assert!(
            matches!(
                owner(&caller(true, is_admin), &scope),
                Err(ToolError::Forbidden { .. })
            ),
            "admin={is_admin}"
        );
    }
}

fn member(sub: &str, is_admin: bool) -> CodeModeCaller {
    CodeModeCaller::Scoped {
        host_context: Default::default(),
        sub: Some(sub.into()),
        capabilities: CodeModeCallerCapabilities {
            can_read: true,
            can_execute: true,
            can_use_snippets: is_admin,
            is_admin,
        },
    }
}

#[test]
fn every_scope_of_a_subject_shares_one_retention_owner() {
    let root = Path::new("run");
    let tools = |name: &str| ToolScope::new(vec![], vec![name.into()]);
    let restricted = hex::encode(Sha256::digest(b"restricted:alice"));
    for caller in [member("alice", false), member("alice", true)] {
        for scope in [tools("a::x"), tools("a::y")] {
            assert_eq!(retention_owner(&caller, &scope, root), restricted);
        }
    }
    let unscoped = ToolScope::default();
    let admin = member("alice", true);
    assert_eq!(
        retention_owner(&admin, &unscoped, root),
        owner(&admin, &unscoped).expect("owner"),
        "unscoped operator runs keep their own window"
    );
    assert_ne!(
        retention_owner(&member("bob", false), &tools("a::x"), root),
        restricted
    );
}

#[tokio::test]
async fn scopes_that_share_retention_still_cannot_reach_each_others_artifacts() {
    let store = tempfile::tempdir().expect("store");
    let caller = member("alice", false);
    let scopes = ["a::x", "a::y"].map(|tool| ToolScope::new(vec![], vec![tool.into()]));
    let mut ids = Vec::new();
    for scope in &scopes {
        let root = store.path().join(Ulid::new().to_string());
        let mut receipt = write_code_mode_artifact(
            &root,
            &CodeModeArtifactWrite {
                path: "report.txt".into(),
                content: "private".into(),
                content_type: None,
                encoding: None,
            },
            1024,
            &retention_owner(&caller, scope, &root),
        )
        .await
        .expect("write");
        enroll(&root, &mut receipt, &caller, scope, Made::Deliberately)
            .await
            .expect("enroll");
        ids.push(receipt.artifact_id.expect("id"));
    }
    for (index, scope) in scopes.iter().enumerate() {
        let listed = dispatch_at(store.path(), "list_artifacts", &json!({}), &caller, scope)
            .await
            .expect("list");
        let rows = listed["artifacts"].as_array().expect("rows");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["artifact_id"], ids[index]);
        for (other, id) in ids.iter().enumerate() {
            let params = json!({"artifact_id": id});
            for operation in ["read_artifact", "artifact_info"] {
                let result = dispatch_at(store.path(), operation, &params, &caller, scope).await;
                assert_eq!(result.is_ok(), other == index, "{operation}");
            }
        }
    }
    let listed = dispatch_at(
        store.path(),
        "list_artifacts",
        &json!({}),
        &member("alice", true),
        &ToolScope::default(),
    )
    .await
    .expect("list unscoped");
    assert_eq!(listed["artifacts"], json!([]));
}
