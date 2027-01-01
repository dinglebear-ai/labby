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
fn a_listed_skill_brings_its_server_along_for_skills_alone() {
    let all = scope(|_| {});
    assert!(all.allows_skills_of("github") && !all.allows_skills_of("linear"));
    let one = scope(|it| it.skills = Some(vec!["skill://linear/triage/SKILL.md".into()]));
    assert!(one.allows_skills_of("linear") && !one.allows_upstream("linear"));
    assert!(!one.allows_skills_of("github") && one.allows_upstream("github"));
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
