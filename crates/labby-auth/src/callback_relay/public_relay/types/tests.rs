use super::*;

#[test]
fn relay_target_accepts_live_tailscale_shape() {
    let machine = MachineId::parse("devhost").unwrap();
    let target = RelayTarget::parse(machine, "http://100.99.0.1:38935/callback/devhost").unwrap();
    assert_eq!(
        target.url().as_str(),
        "http://100.99.0.1:38935/callback/devhost"
    );
}

#[test]
fn relay_target_rejects_unsafe_shapes() {
    let cases = [
        "https://100.99.0.1:38935/callback/devhost",
        "http://100.99.0.1:80/callback/devhost",
        "http://127.0.0.1:38935/callback/devhost",
        "http://169.254.169.254:38935/callback/devhost",
        "http://100.99.0.1:38935/callback/other",
        "http://user@100.99.0.1:38935/callback/devhost",
        "http://100.99.0.1:38935/callback/devhost?code=abc",
        "http://100.99.0.1:38935/callback/devhost#frag",
    ];
    for value in cases {
        let machine = MachineId::parse("devhost").unwrap();
        assert!(
            RelayTarget::parse(machine, value).is_err(),
            "{value} should reject"
        );
    }
}

#[test]
fn invalid_param_errors_route_through_tool_error_invalid_param_with_param_field() {
    let cases: Vec<(PublicRelayError, &str)> = vec![
        (
            PublicRelayError::InvalidMachineId("bad id".into()),
            "machine_id",
        ),
        (
            PublicRelayError::InvalidSuffix("bad suffix".into()),
            "suffix",
        ),
        (
            PublicRelayError::InvalidRegistryInput("bad registry".into()),
            "registry",
        ),
        (
            PublicRelayError::InvalidRequestBody("bad body".into()),
            "body",
        ),
    ];

    for (error, expected_param) in cases {
        assert_eq!(error.kind(), "invalid_param");
        let tool_error = error.to_tool_error();
        let value = serde_json::to_value(&tool_error).expect("ToolError should serialize");
        assert_eq!(value["kind"], "invalid_param");
        assert_eq!(
            value["param"], expected_param,
            "expected param field for {error:?}"
        );
        assert!(value.get("message").is_some());
    }
}

#[test]
fn non_invalid_param_errors_still_route_through_sdk_variant() {
    let error = PublicRelayError::ForwarderInitFailed("client build failed".into());
    let tool_error = error.to_tool_error();
    let value = serde_json::to_value(&tool_error).expect("ToolError should serialize");
    assert_eq!(value["kind"], "relay_forwarder_init_failed");
    // The generic Sdk variant has no `param` field.
    assert!(value.get("param").is_none());
}

#[test]
fn is_tailscale_cgnat_boundary_is_100_64_slash_10() {
    // The (64..=127).contains(&octets[1]) check is the CGNAT boundary --
    // exercise both edges on both sides.
    assert!(!is_tailscale_cgnat("100.63.255.255".parse().unwrap()));
    assert!(is_tailscale_cgnat("100.64.0.0".parse().unwrap()));
    assert!(is_tailscale_cgnat("100.127.255.255".parse().unwrap()));
    assert!(!is_tailscale_cgnat("100.128.0.0".parse().unwrap()));
}

#[test]
fn is_tailscale_cgnat_rejects_ipv6_literals() {
    // IPv6 Tailscale CGNAT (fd7a:115c:a1e0::/48) is deliberately out of
    // scope for now -- see the doc comment on `is_tailscale_cgnat`.
    assert!(!is_tailscale_cgnat("fd7a:115c:a1e0::1".parse().unwrap()));
    assert!(!is_tailscale_cgnat("::1".parse().unwrap()));
}

#[test]
fn relay_target_rejects_non_ip_hostname() {
    let machine = MachineId::parse("devhost").unwrap();
    let error = RelayTarget::parse(machine, "http://devhost.example.com:38935/callback/devhost")
        .expect_err("hostname target should reject");
    assert!(matches!(error, PublicRelayError::InvalidTarget(_)));
}

#[test]
fn ensure_complete_import_rejects_empty_but_valid_registry() {
    let report = ImportReport::empty();
    let error = report
        .ensure_complete_import()
        .expect_err("empty import should be rejected");
    assert!(matches!(error, PublicRelayError::InvalidTarget(_)));
    assert!(error.to_string().contains("no valid relay machines"));
}
