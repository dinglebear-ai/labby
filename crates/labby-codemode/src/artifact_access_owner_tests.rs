//! Who owns retrievable artifacts.

use super::*;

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
