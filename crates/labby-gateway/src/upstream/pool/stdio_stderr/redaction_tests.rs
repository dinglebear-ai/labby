/// Everything retained from a child's stderr feeds the termination record,
/// the lifecycle-fallback reason, and startup errors.
#[cfg(unix)]
#[tokio::test]
async fn retained_stderr_carries_no_credentials() {
    let mut child = tokio::process::Command::new("/bin/sh")
        .args([
            "-c",
            "cat >&2 <<'EOF'\n\
             starting on port 8080\n\
             > Authorization: Bearer short-hdr password=hunter2hunter2 api_key=AKIAFIXTURE\n\
             {\"clientSecret\": \"json-secret value\", \"region\": \"eu\"}\n\
             -----BEGIN RSA PRIVATE KEY-----\n\
             Proc-Type: 4,ENCRYPTED\n\
             \n\
             a2V5Ym9keWtleWJvZHk=\n\
             -----END RSA PRIVATE KEY-----\n\
             ready\n\
             EOF",
        ])
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("stderr fixture");
    let diagnostics = super::StdioDiagnostics::default();
    super::forward_upstream_stderr(
        child.stderr.take(),
        "redacted-stderr-fixture".into(),
        None,
        diagnostics.clone(),
    );
    assert!(child.wait().await.expect("fixture exits").success());
    let retained = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let text = diagnostics.snapshot().await;
            if text.ends_with("ready") {
                break text;
            }
        }
    })
    .await
    .expect("all lines retained");
    for secret in [
        "short-hdr",
        "hunter2",
        "AKIAFIXTURE",
        "json-secret",
        "a2V5Ym9keWtleWJvZHk",
    ] {
        assert!(!retained.contains(secret), "{secret} retained: {retained}");
    }
    assert!(retained.contains("starting on port 8080"), "{retained}");
    assert!(retained.contains("\"region\": \"eu\""), "{retained}");
}

#[test]
fn private_key_redaction_ends_with_the_block_even_when_it_is_cut_short() {
    let mut redactor = super::StderrRedactor::default();
    redactor.redact("-----BEGIN PRIVATE KEY-----");
    assert_eq!(redactor.redact("a2V5Ym9keQ=="), "[REDACTED]");
    assert_eq!(
        redactor.redact("server crashed: exit"),
        "server crashed: exit"
    );
    assert_eq!(redactor.redact("done"), "done");
    redactor.redact("-----BEGIN CERTIFICATE-----");
    assert_eq!(redactor.redact("cHVibGlj"), "cHVibGlj");
}
