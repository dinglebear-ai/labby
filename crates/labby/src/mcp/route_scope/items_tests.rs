use super::*;

fn scope(edit: impl FnOnce(&mut GatewayLoadoutConfig)) -> McpRouteScope {
    let mut loadout = GatewayLoadoutConfig {
        name: "one".into(),
        upstreams: vec!["github".into()],
        ..Default::default()
    };
    edit(&mut loadout);
    let mut scope = McpRouteScope::protected_subset("one", ["github"], ["snippets"], true);
    scope.bind_loadout_authority(&loadout);
    scope
}

#[test]
fn listed_files_need_no_service_selection() {
    let files = |files: Option<Vec<String>>| scope(|it| it.files = files);
    assert!(files(Some(vec!["a".into()])).allows_service("stash"));
    assert!(!files(Some(Vec::new())).allows_service("stash"));
    assert!(!files(None).allows_service("stash"));
}

#[test]
fn lists_change_the_authority_key_and_their_absence_does_not() {
    let key = |scope: &McpRouteScope| scope.notification_authority_key();
    let all = scope(|_| {});
    let one = scope(|it| it.files = Some(vec!["a".into()]));
    let none = scope(|it| it.files = Some(Vec::new()));
    assert_ne!(key(&all), key(&one));
    assert_ne!(key(&one), key(&none));
    assert_ne!(key(&all), key(&none));
    assert_eq!(all.only_files(), None);
    assert_eq!(none.only_files(), Some(&BTreeSet::new()));
    assert_eq!(McpRouteScope::Root.only_snippets(), None);
}
