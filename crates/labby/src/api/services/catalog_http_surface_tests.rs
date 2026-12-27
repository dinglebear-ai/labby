use std::collections::HashSet;

use super::catalog_service_enabled;

#[test]
fn catalog_only_lists_enabled_services_with_an_http_surface() {
    let enabled = HashSet::from(["gateway".to_owned(), "lab_admin".to_owned()]);
    assert!(catalog_service_enabled(&enabled, "gateway"));
    assert!(!catalog_service_enabled(&enabled, "lab_admin"));
    assert!(!catalog_service_enabled(&enabled, "server_logs"));
}
