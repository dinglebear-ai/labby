use super::*;
fn rows() -> Vec<(String, f32)> {
    vec![("first".to_owned(), 0.9), ("second".to_owned(), 0.6)]
}

#[test]
fn only_permute_known_ids_and_keep_blend_scale() {
    let mut r = rows();
    let answer = json!({"answers":{"tool":{"probabilities":{"A":0.1,"B":0.8,"Z":0.1}}}});
    assert_eq!(apply(&answer, &mut r), Some(()));
    assert_eq!(
        r,
        vec![("second".to_owned(), 0.9), ("first".to_owned(), 0.6)]
    );
}
#[test]
fn invalid_or_abstaining_response_keeps_order() {
    for p in [
        json!({"A":0,"B":0.1,"Z":0.9}),
        json!({"A":0,"X":1,"Z":0}),
        json!({"A":-1,"B":2,"Z":0}),
        json!({"B":1}),
    ] {
        let mut r = rows();
        assert_eq!(
            apply(&json!({"answers":{"tool":{"probabilities":p}}}), &mut r),
            None
        );
        assert_eq!(r, rows());
    }
}
#[test]
fn only_shortlisted_metadata_is_sent() {
    let entries =
        ["foo", "bar", "not_visible"].map(|n| CatalogDescriptor::tool("test", n, n, None, None));
    let r = entries[..2]
        .iter()
        .map(|e| (e.id.clone(), 0.8))
        .collect::<Vec<_>>();
    let p = payload("find", &entries, &r).unwrap();
    assert!(!p.to_string().contains("not_visible"));
    assert!(payload("find", &entries[..1], &r).is_none());
    assert!(payload(&"a".repeat(2049), &entries, &r).is_none());
}

#[test]
fn exact_name_or_path_but_never_hidden_or_partial() {
    let entries = ["list_clients", "delete_client"]
        .map(|n| CatalogDescriptor::tool("wifi", n, "", None, None));
    let allowed = std::collections::BTreeSet::from([entries[0].id.as_str()]);
    for q in ["list_clients", " WIFI.list_clients "] {
        assert!(exact_visible_tool(q, &entries, &allowed));
    }
    for q in [
        "list",
        "clients",
        "connected clients",
        "delete_client",
        "wifi.delete_client",
    ] {
        assert!(!exact_visible_tool(q, &entries, &allowed));
    }
}
