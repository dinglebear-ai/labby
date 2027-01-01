use std::time::Duration;

use super::LabConfig;

/// Interceptors take their time before and after the call they surround.
#[test]
fn http_request_timeout_leaves_room_for_interceptors() {
    let plain = LabConfig::default().http_request_timeout();
    let with = |toml_src: &str| {
        let cfg = toml::from_str::<LabConfig>(toml_src).expect("config parses");
        cfg.validate().expect("config validates");
        cfg.http_request_timeout()
    };
    let settings = "total_timeout_ms = 60000\n\
                    [[mcp.extensions.interceptors.use]]\nserver = \"guard\"\nname = \"x\"";
    assert_eq!(
        with(&format!(
            "[mcp.extensions.interceptors]\nenabled = true\n{settings}"
        )),
        plain + Duration::from_mins(2)
    );
    assert_eq!(
        with(&format!(
            "[mcp.extensions.interceptors]\nenabled = false\n{settings}"
        )),
        plain
    );
}
