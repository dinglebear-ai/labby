use super::bound_skill_library_context;

#[test]
fn a_bound_route_cannot_be_redirected_by_headers() {
    assert_eq!(
        bound_skill_library_context(Some("project-b"), None, "project-a", None)
            .unwrap_err()
            .kind(),
        "forbidden"
    );
    assert_eq!(
        bound_skill_library_context(None, Some("team-a"), "project-a", Some("team-b"))
            .unwrap_err()
            .kind(),
        "forbidden"
    );
    // The route's Team is injected even when the header omits it.
    assert_eq!(
        bound_skill_library_context(Some("project-a"), Some("team-a"), "project-a", None).unwrap(),
        Some("team-a".to_owned())
    );
    // An unbound route keeps the caller's selection.
    assert_eq!(
        bound_skill_library_context(None, None, "project-a", Some("team-x")).unwrap(),
        Some("team-x".to_owned())
    );
}
