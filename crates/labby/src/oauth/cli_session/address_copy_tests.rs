use super::*;

#[test]
fn client_setup_uses_its_own_address_wording_without_changing_the_requirement() {
    assert_eq!(
        CLIENT_SETUP.https,
        "Client setup needs an HTTPS server address"
    );
    assert!(CLIENT_SETUP.origin.starts_with("Client setup"));
    assert!(CLIENT_SETUP.guidance.contains("--server-url"));
    assert!(CLIENT_SETUP.guidance.contains("requires HTTPS"));
    assert!(!CLIENT_SETUP.guidance.contains("signing in"));
    assert!(BROWSER_SIGN_IN.https.starts_with("Browser sign-in"));
}
