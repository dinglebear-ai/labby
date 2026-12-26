use super::*;

#[test]
fn a_local_http_server_is_set_up_with_the_bearer_token() {
    let local = url::Url::parse("http://127.0.0.1:8765").unwrap();
    let remote = url::Url::parse("https://labby.example").unwrap();
    for requested in [None, Some(SetupOauthArg::None)] {
        assert_eq!(
            client_auth_for(&local, requested).unwrap(),
            Some(ClientAuth::Bearer)
        );
    }
    assert!(client_auth_for(&local, Some(SetupOauthArg::Google)).is_err());

    assert_eq!(client_auth_for(&remote, None).unwrap(), None);
    assert_eq!(
        client_auth_for(&remote, Some(SetupOauthArg::Google)).unwrap(),
        Some(ClientAuth::OAuth)
    );
}
