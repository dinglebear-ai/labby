use super::*;

fn server(value: serde_json::Value) -> ServerView {
    let mut base = serde_json::to_value(ServerView::default()).expect("default view");
    for (key, field) in value.as_object().expect("fields") {
        base[key] = field.clone();
    }
    serde_json::from_value(base).expect("server view")
}

#[test]
fn a_server_nobody_contacted_is_not_counted_as_connected() {
    let warming = serde_json::json!([{"code": "catalog_warming", "message": "not yet"}]);
    let servers = vec![
        server(serde_json::json!({"enabled": true, "connected": true})),
        server(serde_json::json!({"enabled": true, "connected": true, "warnings": warming})),
        server(serde_json::json!({
            "enabled": true, "connected": true,
            "warnings": [{"code": "tools_failed", "message": "tools could not be read"}],
        })),
        server(serde_json::json!({"enabled": true, "connected": false})),
        server(serde_json::json!({"enabled": false, "connected": false})),
    ];
    assert_eq!(
        servers.iter().map(server_status).collect::<Vec<_>>(),
        [
            ServerStatus::Connected,
            ServerStatus::NotContacted,
            ServerStatus::NeedsAttention,
            ServerStatus::Offline,
            ServerStatus::Off,
        ]
    );
    assert_eq!(
        status_counts(&servers),
        "(1 connected, 1 needs attention, 1 not checked, 1 offline, 1 off)"
    );
    assert_eq!(
        status_counts(&servers[..1]),
        "(1 connected, 0 offline, 0 off)"
    );
}

#[test]
fn warning_text_is_cut_to_one_line_between_characters() {
    assert_eq!(one_line(" a\n b\t c "), "a b c");
    assert_eq!(one_line(&"é".repeat(80)), "é".repeat(80));
    assert_eq!(one_line(&"é".repeat(81)), format!("{}…", "é".repeat(80)));
}
