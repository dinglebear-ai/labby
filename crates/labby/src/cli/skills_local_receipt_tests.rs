use super::local_catalog_only;

#[test]
fn only_list_and_search_on_two_empty_topologies_are_eligible() {
    for action in ["skills.list", "skills.search"] {
        assert!(local_catalog_only(action, true, true));
        assert!(!local_catalog_only(action, false, true));
        assert!(!local_catalog_only(action, true, false));
    }
    for action in ["skills.get", "skills.read", "other.list"] {
        assert!(!local_catalog_only(action, true, true));
    }
}
