use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, InputRequiredResult, MetaObject,
};
use serde_json::{Map, Value, json};

use super::{
    DeclaredFiles, FILES_EXTENSION_ID, FilesCallBinding, FilesRetry, TargetKind, finish_response,
    open_request_state, validate_targets,
};

fn upload(extra: Value) -> Value {
    let mut target = json!({
        "fileId": "f1",
        "url": "https://storage.example/u?sig=abc",
        "credentials": "omit",
    });
    if let (Some(target), Some(extra)) = (target.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            target.insert(key.clone(), value.clone());
        }
    }
    target
}

fn download(extra: Value) -> Value {
    let mut target = json!({
        "mimeType": "text/plain",
        "size": 3,
        "url": "https://storage.example/d?sig=abc",
        "credentials": "omit",
    });
    if let (Some(target), Some(extra)) = (target.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            target.insert(key.clone(), value.clone());
        }
    }
    target
}

fn check_upload(target: Value) -> Result<(), &'static str> {
    validate_targets(&json!([target]), TargetKind::Upload)
}

fn check_download(target: Value) -> Result<(), &'static str> {
    validate_targets(&json!([target]), TargetKind::Download)
}

#[test]
fn accepts_presigned_put_post_form_and_download_targets() {
    check_upload(upload(json!({}))).unwrap();
    check_upload(upload(
        json!({"method": "PUT", "headers": {"Content-Type": "text/plain", "x-amz-acl": "private"}}),
    ))
    .unwrap();
    check_upload(upload(json!({
        "method": "POST",
        "form": {"fields": [{"name": "key", "value": "uploads/f1"}], "fileField": "file"},
        "expiresAt": "2027-01-01T00:00:00Z",
        "_meta": {"vendor": 1},
    })))
    .unwrap();
    // A null member counts as absent.
    check_upload(upload(json!({"path": null, "headers": null}))).unwrap();
    check_download(download(json!({
        "name": "a.txt",
        "digest": {"algorithm": "sha-256", "value": "n4bQgYhMfWWaL-qgxVrQFaO_TxsrC4Is0V1sFbDwCgg"},
    })))
    .unwrap();
}

#[test]
fn refuses_targets_a_pass_through_gateway_must_not_hand_out() {
    let refused = [
        upload(json!({"url": null, "path": "/files/f1"})),
        upload(json!({"path": "/files/f1"})),
        upload(json!({"url": null})),
        upload(json!({"credentials": "include"})),
        upload(json!({"credentials": null})),
        upload(json!({"credentials": "same-origin"})),
        upload(json!({"url": "http://storage.example/u"})),
        upload(json!({"url": "https://user:pw@storage.example/u"})),
        upload(json!({"url": "/relative"})),
    ];
    for target in refused {
        assert!(check_upload(target.clone()).is_err(), "{target}");
    }
}

#[test]
fn refuses_headers_the_client_must_set_itself() {
    for name in [
        "Authorization",
        "cookie",
        "Host",
        "Content-Length",
        "Transfer-Encoding",
        "Origin",
        "User-Agent",
        "Proxy-Authorization",
        "Sec-Fetch-Site",
    ] {
        let target = upload(json!({"headers": {name: "x"}}));
        assert!(check_upload(target).is_err(), "{name}");
    }
    assert!(check_upload(upload(json!({"headers": {"X-Ok": "a\r\nInjected: b"}}))).is_err());
    assert!(check_upload(upload(json!({"headers": {"Bad Name": "x"}}))).is_err());
    assert!(check_upload(upload(json!({"headers": {"X-Num": 1}}))).is_err());
}

#[test]
fn enforces_upload_member_rules() {
    assert!(check_upload(upload(json!({"fileId": ""}))).is_err());
    assert!(check_upload(upload(json!({"fileId": "x".repeat(129)}))).is_err());
    assert!(check_upload(upload(json!({"method": "PATCH"}))).is_err());
    assert!(check_upload(upload(json!({"unknown": true}))).is_err());
    assert!(check_upload(upload(json!({"expiresAt": "tomorrow"}))).is_err());
    // A form needs POST, a fileField, and no framing headers.
    assert!(check_upload(upload(json!({"form": {"fields": [], "fileField": "file"}}))).is_err());
    assert!(check_upload(upload(json!({"method": "POST", "form": {"fields": []}}))).is_err());
    assert!(
        check_upload(upload(json!({
            "method": "POST",
            "form": {"fields": [], "fileField": "file"},
            "headers": {"Content-Type": "multipart/form-data"},
        })))
        .is_err()
    );
    assert!(
        check_upload(upload(json!({
            "method": "POST",
            "form": {"fields": [{"name": "file", "value": "x"}], "fileField": "file"},
        })))
        .is_err()
    );
    // Two targets for one file.
    assert!(
        validate_targets(
            &json!([upload(json!({})), upload(json!({}))]),
            TargetKind::Upload
        )
        .is_err()
    );
    assert!(validate_targets(&json!([]), TargetKind::Upload).is_err());
    assert!(validate_targets(&json!({}), TargetKind::Upload).is_err());
}

#[test]
fn enforces_download_member_rules() {
    assert!(check_download(download(json!({"mimeType": null}))).is_err());
    assert!(check_download(download(json!({"size": -1}))).is_err());
    assert!(check_download(download(json!({"size": 1.5}))).is_err());
    assert!(
        check_download(download(
            json!({"digest": {"algorithm": "md5", "value": "x"}})
        ))
        .is_err()
    );
    assert!(check_download(download(json!({"fileId": "f1"}))).is_err());
}

#[test]
fn declaration_reads_directions_and_ignores_unknown_revisions() {
    let settings = |value: Value| value.as_object().cloned().unwrap();
    assert_eq!(
        DeclaredFiles::from_settings(&settings(json!({"upload": {}, "download": {}}))),
        DeclaredFiles {
            upload: true,
            download: true
        }
    );
    assert_eq!(
        DeclaredFiles::from_settings(&settings(json!({"upload": true}))),
        DeclaredFiles::default()
    );
    assert_eq!(
        DeclaredFiles::from_settings(&settings(json!({"revision": "x", "upload": {}}))),
        DeclaredFiles::default()
    );
    assert_eq!(DeclaredFiles::from_meta(None), DeclaredFiles::default());
}

#[test]
fn binding_ignores_member_order_and_number_spelling() {
    let args = |value: Value| value.as_object().cloned();
    let a = FilesCallBinding::new(
        "s",
        None,
        "t",
        args(json!({"a": 1, "b": {"y": 2, "x": [1.0]}})).as_ref(),
    );
    let b = FilesCallBinding::new(
        "s",
        None,
        "t",
        args(json!({"b": {"x": [1], "y": 2.0}, "a": 1.0})).as_ref(),
    );
    assert_eq!(a.associated_data, b.associated_data);
    let c = FilesCallBinding::new("s", Some("actor"), "t", args(json!({"a": 1})).as_ref());
    let d = FilesCallBinding::new("s", None, "t", args(json!({"a": 1})).as_ref());
    assert_ne!(c.associated_data, d.associated_data);
}

fn upload_request(targets: Value) -> CallToolResponse {
    InputRequiredResult::from_request_state("inner")
        .with_meta(MetaObject(Map::from_iter([(
            FILES_EXTENSION_ID.to_owned(),
            json!({ "uploads": targets }),
        )])))
        .into()
}

const BOTH: DeclaredFiles = DeclaredFiles {
    upload: true,
    download: true,
};

#[test]
fn sealed_state_opens_only_for_its_binding_and_carries_the_upload_flag() {
    let binding = FilesCallBinding::new("s", None, "t", None);
    let CallToolResponse::InputRequired(input) = finish_response(
        upload_request(json!([upload(json!({}))])),
        &binding,
        BOTH,
        FilesRetry::None,
        None,
    ) else {
        panic!("expected input_required");
    };
    let state = input.request_state.unwrap();

    let mut retry = CallToolRequestParams::new("t");
    retry.request_state = Some(state.clone());
    assert_eq!(
        open_request_state(&mut retry, &binding).unwrap(),
        FilesRetry::Retry {
            upload_issued: true
        }
    );
    assert_eq!(retry.request_state.as_deref(), Some("inner"));

    let other = FilesCallBinding::new("s", None, "other-tool", None);
    let mut retry = CallToolRequestParams::new("t");
    retry.request_state = Some(state);
    assert!(open_request_state(&mut retry, &other).is_err());

    // An upstream's own state is not Labby's to open.
    let mut plain = CallToolRequestParams::new("t");
    plain.request_state = Some("rs2.upstream".into());
    assert_eq!(
        open_request_state(&mut plain, &binding).unwrap(),
        FilesRetry::None
    );
    assert_eq!(plain.request_state.as_deref(), Some("rs2.upstream"));
}

#[test]
fn upload_request_without_state_is_refused() {
    let binding = FilesCallBinding::new("s", None, "t", None);
    let mut no_state = upload_request(json!([upload(json!({}))]));
    if let CallToolResponse::InputRequired(input) = &mut no_state {
        input.request_state = None;
    }
    assert!(matches!(
        finish_response(no_state, &binding, BOTH, FilesRetry::None, None),
        CallToolResponse::Complete(CallToolResult {
            is_error: Some(true),
            ..
        })
    ));
}

#[test]
fn non_upload_round_inside_a_files_call_stays_sealed() {
    let binding = FilesCallBinding::new("s", None, "t", None);
    let response = finish_response(
        InputRequiredResult::from_request_state("inner-2").into(),
        &binding,
        BOTH,
        FilesRetry::Retry {
            upload_issued: true,
        },
        None,
    );
    let CallToolResponse::InputRequired(input) = response else {
        panic!("expected input_required");
    };
    let state = input.request_state.unwrap();
    assert!(state.starts_with("lbfiles1."));
    let mut retry = CallToolRequestParams::new("t");
    retry.request_state = Some(state);
    // The upload flag survives the extra round, so a later upload request is
    // still the second one.
    assert_eq!(
        open_request_state(&mut retry, &binding).unwrap(),
        FilesRetry::Retry {
            upload_issued: true
        }
    );
    assert_eq!(retry.request_state.as_deref(), Some("inner-2"));
}

#[test]
fn invalid_downloads_are_left_out_without_failing_the_call() {
    let binding = FilesCallBinding::new("s", None, "t", None);
    let mut result = CallToolResult::success(vec![]);
    result.meta = Some(MetaObject(Map::from_iter([(
        FILES_EXTENSION_ID.to_owned(),
        json!({ "downloads": [download(json!({"credentials": "include"}))], "other": 1 }),
    )])));
    let CallToolResponse::Complete(result) =
        finish_response(result.into(), &binding, BOTH, FilesRetry::None, None)
    else {
        panic!("expected a completed result");
    };
    assert_ne!(result.is_error, Some(true));
    let meta = result.meta.unwrap();
    assert_eq!(meta.0.get(FILES_EXTENSION_ID), Some(&json!({"other": 1})));
    let text = serde_json::to_string(&result.content).unwrap();
    assert!(text.contains("left it out"));
    assert!(!text.contains("sig=abc"));
}

#[test]
fn advertisement_follows_the_visible_upstreams() {
    let settings = |value: Value| value.as_object().cloned().expect("object");
    let upload = settings(json!({"upload": {}}));

    assert_eq!(
        super::advertised_settings(std::iter::empty()),
        None,
        "no upstream, no files"
    );
    assert_eq!(
        super::advertised_settings([&settings(json!({"maxInlineBytes": 10}))]),
        Some(Map::new()),
        "an inline-only upstream gives the extension without upload or a limit"
    );
    assert_eq!(
        super::advertised_settings([
            &settings(json!({})),
            &settings(json!({"upload": {}, "maxInlineBytes": 10, "future": true})),
        ]),
        Some(upload.clone()),
        "upload is offered when one visible upstream offers it; other settings are dropped"
    );
    assert_eq!(
        super::advertised_settings([&settings(json!({"revision": "2099-01-01", "upload": {}}))]),
        None,
        "an unknown revision is no advertisement"
    );
    assert_eq!(
        super::advertised_settings([&settings(json!({"upload": true}))]),
        Some(Map::new()),
        "a malformed upload setting is ignored"
    );
}

fn relay_issuer(
    arguments: &Map<String, Value>,
    relay: crate::config::FilesRelayMode,
) -> crate::mcp::files_relay::RelayIssuer<'_> {
    crate::mcp::files_relay::RelayIssuer {
        upstream: "files",
        oauth_subject: None,
        caller: crate::mcp::files_relay::RelayCaller::from_auth(
            &crate::mcp::route_scope::McpRouteScope::Root,
            None,
        ),
        arguments: Some(arguments),
        settings: super::FilesSettings {
            relay,
            ..super::FilesSettings::default()
        },
    }
}

fn first_upload(response: CallToolResponse) -> Value {
    let CallToolResponse::InputRequired(input) = response else {
        panic!("expected input_required, got {response:?}");
    };
    input.meta.expect("meta").0[FILES_EXTENSION_ID]["uploads"][0].clone()
}

#[test]
fn relay_off_refuses_path_targets_and_all_relays_presigned_ones() {
    use crate::config::FilesRelayMode;
    let binding = FilesCallBinding::new("s", None, "t", None);
    let arguments = json!({"file": {"id": "f", "mimeType": "text/plain", "size": 3}})
        .as_object()
        .cloned()
        .unwrap();
    let path_target = json!({"fileId": "f", "path": "/storage/k", "credentials": "omit"});

    let off = relay_issuer(&arguments, FilesRelayMode::Off);
    let response = finish_response(
        upload_request(json!([path_target.clone()])),
        &binding,
        BOTH,
        FilesRetry::None,
        Some(&off),
    );
    let CallToolResponse::Complete(result) = response else {
        panic!("relay off refuses a path target");
    };
    assert_eq!(result.is_error, Some(true));

    let default = relay_issuer(&arguments, FilesRelayMode::PathIncludeOnly);
    let presigned = upload(json!({"fileId": "f"}));
    let kept = first_upload(finish_response(
        upload_request(json!([presigned.clone()])),
        &binding,
        BOTH,
        FilesRetry::None,
        Some(&default),
    ));
    assert_eq!(
        kept, presigned,
        "the default passes presigned targets through"
    );

    let all = relay_issuer(&arguments, FilesRelayMode::All);
    let relayed = first_upload(finish_response(
        upload_request(json!([presigned])),
        &binding,
        BOTH,
        FilesRetry::None,
        Some(&all),
    ));
    assert!(
        relayed["path"]
            .as_str()
            .is_some_and(|path| path.starts_with("/labby-files/"))
    );
    assert_eq!(relayed["credentials"], "include");
}

#[test]
fn path_downloads_are_relayed_with_their_size_and_digest() {
    use crate::config::FilesRelayMode;
    let binding = FilesCallBinding::new("s", None, "t", None);
    let arguments = Map::new();
    let issuer = relay_issuer(&arguments, FilesRelayMode::PathIncludeOnly);
    let download = json!({
        "name": "orders.csv", "mimeType": "text/csv", "size": 4,
        "path": "/storage/orders", "credentials": "omit"
    });
    let mut result = CallToolResult::success(vec![]);
    result.meta = Some(MetaObject(Map::from_iter([(
        FILES_EXTENSION_ID.to_owned(),
        json!({ "downloads": [download] }),
    )])));
    let CallToolResponse::Complete(result) = finish_response(
        result.into(),
        &binding,
        BOTH,
        FilesRetry::None,
        Some(&issuer),
    ) else {
        panic!("expected a complete result");
    };
    let relayed = &result.meta.expect("meta").0[FILES_EXTENSION_ID]["downloads"][0];
    assert_eq!(relayed["size"], 4);
    assert_eq!(relayed["mimeType"], "text/csv");
    assert_eq!(relayed["credentials"], "include");
    assert!(
        relayed["path"]
            .as_str()
            .is_some_and(|path| path.starts_with("/labby-files/"))
    );
}

#[test]
fn the_installation_key_survives_a_restart_and_rejects_a_corrupt_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(super::STATE_KEY_FILE);
    let first = super::load_or_create_key(&path).expect("created");
    let again = super::load_or_create_key(&path).expect("read back");
    assert_eq!(first, again, "a second process reads the same key");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the key file is owner-only");
    }
    std::fs::write(&path, b"short").unwrap();
    let error = super::load_or_create_key(&path).expect_err("fails closed");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "no temporary key files are left behind"
    );
}

#[test]
fn concurrent_first_starts_agree_on_one_key() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(super::STATE_KEY_FILE);
    let keys: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|_| scope.spawn(|| super::load_or_create_key(&path)))
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect()
    });
    let first = keys[0].as_ref().expect("a key");
    assert!(keys.iter().all(|key| key.as_ref().ok() == Some(first)));
}

#[test]
fn a_repaired_key_file_works_without_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(super::STATE_KEY_FILE);
    std::fs::write(&path, b"short").unwrap();
    let cell = std::sync::OnceLock::new();
    assert!(super::state_key_in(&cell, Some(&path)).is_none());
    std::fs::remove_file(&path).unwrap();
    let key = super::state_key_in(&cell, Some(&path)).expect("tries again");
    // Once loaded, the key stays for the life of the process.
    std::fs::write(&path, b"short").unwrap();
    let again = super::state_key_in(&cell, Some(&path)).expect("kept");
    assert_eq!(key.ticket_key, again.ticket_key);
}

#[test]
#[allow(clippy::panic)]
fn a_stdio_client_gets_only_presigned_targets() {
    use crate::mcp::files_extension::for_stdio_client;
    use rmcp::model::{CallToolResponse, InputRequiredResult, MetaObject};
    let meta = |member: &str, target: Value| {
        MetaObject(Map::from_iter([(
            FILES_EXTENSION_ID.to_owned(),
            json!({ member: [target] }),
        )]))
    };
    let relayed = json!({"fileId": "f", "path": "/labby-files/t", "credentials": "include"});
    let presigned =
        json!({"fileId": "f", "url": "https://storage.example/u?sig=1", "credentials": "omit"});

    let upload = |target| {
        CallToolResponse::InputRequired(
            InputRequiredResult::from_request_state("s").with_meta(meta("uploads", target)),
        )
    };
    let CallToolResponse::Complete(refused) = for_stdio_client(upload(relayed.clone())) else {
        panic!("a relay target must not reach a stdio client");
    };
    assert_eq!(refused.is_error, Some(true));
    assert!(matches!(
        for_stdio_client(upload(presigned.clone())),
        CallToolResponse::InputRequired(_)
    ));

    let mut result = CallToolResult::success(vec![]);
    let mut download = relayed;
    download["size"] = json!(1);
    download["mimeType"] = json!("text/plain");
    result.meta = Some(meta("downloads", download));
    let CallToolResponse::Complete(stripped) = for_stdio_client(CallToolResponse::Complete(result))
    else {
        panic!("complete stays complete");
    };
    assert!(
        stripped
            .meta
            .as_ref()
            .and_then(|m| m.0.get(FILES_EXTENSION_ID))
            .is_none()
    );
    assert_eq!(stripped.content.len(), 1);
}
