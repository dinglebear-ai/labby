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
        finish_response(no_state, &binding, BOTH, FilesRetry::None),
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
        finish_response(result.into(), &binding, BOTH, FilesRetry::None)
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
