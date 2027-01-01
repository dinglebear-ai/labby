use super::*;
use crate::CodeModeCallerCapabilities;
use std::collections::BTreeSet;

fn route(snippets: Option<&[&str]>) -> ToolScope {
    let names = snippets.map(|names| names.iter().map(|name| (*name).to_string()).collect());
    ToolScope::scoped_namespaces(vec!["alpha".into()], Vec::new()).with_only_snippets(names)
}

fn caller() -> CodeModeCaller {
    CodeModeCaller::Scoped {
        host_context: Default::default(),
        capabilities: CodeModeCallerCapabilities {
            can_read: true,
            can_execute: true,
            can_use_snippets: true,
            is_admin: false,
        },
        sub: Some("agent".into()),
    }
}

#[test]
fn a_scoped_run_finds_snippets_only_when_its_scope_lists_them() {
    let included =
        |scope: &ToolScope| discovery_render_params(&caller(), CodeModeSurface::Mcp, scope).0;
    assert!(!included(&route(None)));
    assert!(included(&route(Some(&["mine"]))));
    assert!(!included(&route(Some(&["mine"])).read_only()));
    assert!(route(Some(&["mine"])).allows_snippet("mine"));
    assert!(!route(Some(&["mine"])).allows_snippet("other"));
    assert!(!route(Some(&[])).allows_snippet("mine"));
}

#[test]
fn a_declared_tool_list_keeps_the_snippets_of_its_caller() {
    let declared = crate::snippet::tool_declarations::SnippetToolDeclarations::try_from(vec![
        "alpha::read".to_string(),
    ])
    .unwrap();
    let scope = declared.intersect(&route(Some(&["mine"])));
    assert_eq!(
        scope.only_snippets(),
        Some(&BTreeSet::from(["mine".to_string()]))
    );
}

#[test]
fn a_source_is_within_a_lookup_only_if_its_snippets_are() {
    let within = |source: &ToolScope, lookup: &ToolScope| {
        source_capability_within_lookup(&source.fingerprint(), &lookup.fingerprint())
    };
    let (one, two) = (route(Some(&["a"])), route(Some(&["a", "b"])));
    assert!(within(&one, &two));
    assert!(!within(&two, &one));
    assert!(!within(&route(None), &one));
    assert_ne!(one.fingerprint(), two.fingerprint());
}
