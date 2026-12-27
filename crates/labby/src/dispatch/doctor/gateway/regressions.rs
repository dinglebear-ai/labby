use super::*;

#[test]
fn a_daemon_audit_contributes_upstreams_and_degradations() {
    let finding = |service: &str, check: &str, severity| Finding {
        service: service.to_string(),
        check: check.to_string(),
        severity,
        message: String::new(),
    };
    let findings = daemon_findings(Report {
        findings: vec![
            finding("lab", "config:~/.codex", Severity::Warn),
            finding("lab", "capability:startup_config", Severity::Ok),
            finding("lab", "capability:log_file_unavailable", Severity::Fail),
            finding("gateway", "upstream:one", Severity::Ok),
            finding("oauth_relay", "registry:missing", Severity::Warn),
        ],
    });
    let checks = findings
        .iter()
        .map(|finding| finding.check.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        checks,
        ["daemon:capability:log_file_unavailable", "upstream:one"]
    );
}
