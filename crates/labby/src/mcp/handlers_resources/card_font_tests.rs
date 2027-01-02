//! Every card carries its own font, because an app that shows it may not have it.

use super::*;

#[test]
fn every_card_carries_its_font() {
    for html in [
        code_mode_app_html(CODE_MODE_APP_URI, None).expect("known resource"),
        server_logs_app_html(SERVER_LOGS_APP_URI).expect("server logs resource"),
    ] {
        assert!(html.contains("@font-face{font-family:\"IBM Plex Sans\""));
    }
}
