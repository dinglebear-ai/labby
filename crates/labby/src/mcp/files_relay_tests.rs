use serde_json::{Map, Value, json};

use super::*;
use crate::config::FilesRelayMode;
use crate::mcp::files_extension::FilesSettings;

fn object(value: Value) -> Map<String, Value> {
    value.as_object().expect("object").clone()
}

fn caller(subject: &str) -> RelayCaller {
    RelayCaller(serde_json::to_vec(&("lbrelay1", Some(subject), None::<&str>)).unwrap())
}

fn arguments() -> Map<String, Value> {
    object(json!({
        "folderId": "f1",
        "files": [{"id": "file-1", "name": "a.txt", "mimeType": "text/plain", "size": 3}],
        "other": {"id": "not-a-file"}
    }))
}

fn issuer(arguments: &Map<String, Value>, settings: FilesSettings) -> RelayIssuer<'_> {
    RelayIssuer {
        upstream: "files",
        oauth_subject: Some("oauth-sub"),
        caller: caller("alice"),
        arguments: Some(arguments),
        settings,
    }
}

fn ticket_of(relayed: &Value) -> &str {
    relay_token(relayed["path"].as_str().expect("path")).expect("ticket")
}

#[test]
fn modes_choose_which_targets_to_relay() {
    let path = object(json!({"path": "/u", "credentials": "omit"}));
    let include = object(json!({"url": "https://up.example.com/u", "credentials": "include"}));
    let presigned = object(json!({"url": "https://s3.example.com/u?sig=x", "credentials": "omit"}));
    for target in [&path, &include, &presigned] {
        assert!(!should_relay(target, FilesRelayMode::Off));
        assert!(should_relay(target, FilesRelayMode::All));
    }
    assert!(should_relay(&path, FilesRelayMode::PathIncludeOnly));
    assert!(should_relay(&include, FilesRelayMode::PathIncludeOnly));
    assert!(!should_relay(&presigned, FilesRelayMode::PathIncludeOnly));
}

#[test]
fn an_upload_relay_target_keeps_the_method_and_type_and_hides_the_original() {
    let arguments = arguments();
    let issuer = issuer(&arguments, FilesSettings::default());
    let original = object(json!({
        "fileId": "file-1",
        "path": "/storage/secret-key",
        "method": "POST",
        "headers": {"content-type": "text/plain", "X-Amz-Sig": "secret-sig"},
        "credentials": "omit",
        "expiresAt": "2099-01-01T00:00:00Z",
        "_meta": {"note": "x"}
    }));
    let mut so_far = 0;
    let relayed = issuer
        .relay_upload(&original, &mut so_far)
        .expect("relayed");
    assert_eq!(so_far, 3);
    assert_eq!(relayed["fileId"], "file-1");
    assert_eq!(relayed["method"], "POST");
    assert_eq!(relayed["credentials"], "include");
    assert_eq!(relayed["headers"], json!({"Content-Type": "text/plain"}));
    assert!(relayed.get("form").is_none());
    assert!(relayed.get("_meta").is_none());
    let path = relayed["path"].as_str().unwrap();
    assert!(path.starts_with("/labby-files/"), "{path}");
    assert!(files_transfer::is_valid_target_path(path));
    let text = relayed.to_string();
    assert!(
        !text.contains("secret"),
        "the original target stays hidden: {text}"
    );
    // The ticket is capped at the relay lifetime, well before 2099.
    let expires: jiff::Timestamp = relayed["expiresAt"].as_str().unwrap().parse().unwrap();
    assert!(expires < "2030-01-01T00:00:00Z".parse::<jiff::Timestamp>().unwrap());
}

#[test]
fn a_form_target_is_presented_without_form_or_headers() {
    let arguments = arguments();
    let issuer = issuer(&arguments, FilesSettings::default());
    let original = object(json!({
        "fileId": "file-1", "url": "https://up.example.com/form", "method": "POST",
        "credentials": "include",
        "form": {"fields": [{"name": "policy", "value": "p"}], "fileField": "file"}
    }));
    let relayed = issuer.relay_upload(&original, &mut 0).expect("relayed");
    assert!(relayed.get("form").is_none());
    assert!(relayed.get("headers").is_none());
    assert_eq!(relayed["method"], "POST");
}

#[test]
fn a_relay_target_never_outlives_the_original() {
    let arguments = arguments();
    let issuer = issuer(&arguments, FilesSettings::default());
    let soon = jiff::Timestamp::now()
        .checked_add(jiff::SignedDuration::from_secs(90))
        .unwrap();
    let original = object(json!({
        "fileId": "file-1", "path": "/u", "credentials": "omit",
        "expiresAt": soon.to_string()
    }));
    let relayed = issuer.relay_upload(&original, &mut 0).expect("relayed");
    let expires: jiff::Timestamp = relayed["expiresAt"].as_str().unwrap().parse().unwrap();
    assert!(expires <= soon);
    assert!(expires > jiff::Timestamp::now());
}

#[test]
fn uploads_must_name_a_declared_file_within_the_limits() {
    let arguments = arguments();
    let issuer = issuer(&arguments, FilesSettings::default());
    let unknown = object(json!({"fileId": "other", "path": "/u", "credentials": "omit"}));
    assert!(issuer.relay_upload(&unknown, &mut 0).is_err());

    let small = FilesSettings {
        max_file_bytes: 2,
        ..FilesSettings::default()
    };
    let target = object(json!({"fileId": "file-1", "path": "/u", "credentials": "omit"}));
    assert!(
        issuer_with(&arguments, small)
            .relay_upload(&target, &mut 0)
            .is_err()
    );

    let per_call = FilesSettings {
        max_call_bytes: 5,
        ..FilesSettings::default()
    };
    let call_limited = issuer_with(&arguments, per_call);
    let mut so_far = 3;
    assert!(call_limited.relay_upload(&target, &mut so_far).is_err());
}

fn issuer_with(arguments: &Map<String, Value>, settings: FilesSettings) -> RelayIssuer<'_> {
    issuer(arguments, settings)
}

#[test]
fn a_download_relay_target_keeps_size_and_digest() {
    let arguments = arguments();
    let issuer = issuer(&arguments, FilesSettings::default());
    let original = object(json!({
        "name": "orders.csv", "mimeType": "text/csv", "size": 10,
        "digest": {"algorithm": "sha-256", "value": "abc"},
        "path": "/storage/orders", "credentials": "omit", "headers": {"X-Secret": "s"}
    }));
    let relayed = issuer.relay_download(&original, &mut 0).expect("relayed");
    for member in ["name", "mimeType", "size", "digest"] {
        assert_eq!(relayed[member], original[member], "{member}");
    }
    assert!(relayed.get("headers").is_none());
    assert_eq!(relayed["credentials"], "include");
    let too_big = FilesSettings {
        max_file_bytes: 9,
        ..FilesSettings::default()
    };
    assert!(
        issuer_with(&arguments, too_big)
            .relay_download(&original, &mut 0)
            .is_err()
    );
    // Downloads of one result share the per-call limit.
    let call_limit = FilesSettings {
        max_call_bytes: 15,
        ..FilesSettings::default()
    };
    let issuer = issuer_with(&arguments, call_limit);
    let mut total = 0;
    assert!(issuer.relay_download(&original, &mut total).is_ok());
    assert!(issuer.relay_download(&original, &mut total).is_err());
}

#[test]
fn a_ticket_opens_only_for_its_caller_and_only_untampered() {
    let arguments = arguments();
    let issuer = issuer(&arguments, FilesSettings::default());
    let target = object(json!({"fileId": "file-1", "path": "/storage/k", "credentials": "omit"}));
    let relayed = issuer.relay_upload(&target, &mut 0).expect("relayed");
    let token = ticket_of(&relayed).to_owned();

    let opened = open_ticket(&token, &caller("alice")).expect("opens for alice");
    assert_eq!(opened.kind, 'u');
    assert_eq!(opened.upstream, "files");
    assert_eq!(opened.oauth_subject.as_deref(), Some("oauth-sub"));
    assert_eq!(opened.target["path"], "/storage/k");
    assert_eq!(opened.file.as_ref().map(|file| file.size), Some(3));

    assert!(open_ticket(&token, &caller("mallory")).is_none());
    assert!(open_ticket(&token, &RelayCaller::from_auth(None)).is_none());
    let mut tampered = token.clone();
    let last = tampered.pop().unwrap();
    tampered.push(if last == 'A' { 'B' } else { 'A' });
    assert!(open_ticket(&tampered, &caller("alice")).is_none());
    assert!(open_ticket("not-a-ticket", &caller("alice")).is_none());
}

#[test]
fn an_expired_ticket_does_not_open() {
    let ticket = Ticket {
        kind: 'd',
        upstream: "files".into(),
        oauth_subject: None,
        target: json!({"path": "/d", "credentials": "omit"}),
        file: None,
        expires: jiff::Timestamp::now().as_second() - 1,
    };
    let token = seal_ticket(&ticket, &caller("alice")).unwrap();
    assert!(open_ticket(&token, &caller("alice")).is_none());
}

#[test]
fn relay_tokens_come_only_from_relay_paths() {
    assert_eq!(relay_token("/mcp/labby-files/abc"), Some("abc"));
    assert_eq!(relay_token("/team/mcp/labby-files/abc"), Some("abc"));
    assert_eq!(relay_token("/mcp/labby-files/"), None);
    assert_eq!(relay_token("/mcp/labby-files/a/b"), None);
    assert_eq!(relay_token("/mcp"), None);
    assert_eq!(
        crate::api::route_observability::loggable_request_path("/mcp/labby-files/secret"),
        "/mcp/labby-files/<ticket>"
    );
    assert_eq!(
        crate::api::route_observability::loggable_request_path("/mcp"),
        "/mcp"
    );
}

#[test]
fn file_inputs_are_found_by_id_anywhere_in_the_arguments() {
    let arguments = arguments();
    let file = find_file_input(&arguments, "file-1", 0).expect("found");
    assert_eq!(file.name.as_deref(), Some("a.txt"));
    assert_eq!(file.mime_type, "text/plain");
    assert!(
        find_file_input(&arguments, "not-a-file", 0).is_none(),
        "needs a size"
    );
    let nested = json!({"groups": [[{"id": "f1", "mimeType": "text/plain", "size": 3}]]});
    let file = find_file_input(nested.as_object().unwrap(), "f1", 0).expect("in an inner array");
    assert_eq!(file.mime_type, "text/plain");
}

#[test]
fn an_upstream_without_an_http_address_relays_only_presigned_targets() {
    let presigned = json!({"url": "https://storage.example/u?sig=1", "credentials": "omit"});
    assert!(base_address(None, &presigned).is_some());
    for needs in [
        json!({"path": "/storage/k", "credentials": "omit"}),
        json!({"url": "https://storage.example/u", "credentials": "include"}),
    ] {
        assert!(base_address(None, &needs).is_none(), "{needs}");
    }
    let mcp = url::Url::parse("https://upstream.example/mcp").unwrap();
    assert_eq!(base_address(Some(mcp.clone()), &presigned), Some(mcp));
}
