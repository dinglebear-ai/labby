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
             \x1b[3mtoken\x1b[0m\x1b[2m=\x1b[0m\"colored-secret\"\n\
             \x1b[33m-----BEGIN PRIVATE KEY-----\x1b[0m\n\
             \x1b[33mY29sb3JlZGtleQ==\x1b[0m\n\
             \x1b[33m-----END PRIVATE KEY-----\x1b[0m\n\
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
        "colored-secret",
        "Y29sb3JlZGtleQ",
    ] {
        assert!(!retained.contains(secret), "{secret} retained: {retained}");
    }
    assert!(retained.contains("starting on port 8080"), "{retained}");
    assert!(retained.contains("\"region\": \"eu\""), "{retained}");
}

#[test]
fn private_key_redaction_ends_with_the_block_even_when_it_is_cut_short() {
    let mut redactor = super::StderrRedactor::default();
    assert!(!redactor.is_key_material("-----BEGIN PRIVATE KEY-----"));
    assert!(redactor.is_key_material("a2V5Ym9keQ=="));
    assert!(!redactor.is_key_material("server crashed: exit"));
    assert!(!redactor.is_key_material("done"));
    assert!(!redactor.is_key_material("-----BEGIN CERTIFICATE-----"));
    assert!(!redactor.is_key_material("cHVibGlj"));
}

/// The rate cap drops lines from the log, not from the private-key tracking.
#[cfg(unix)]
#[tokio::test]
async fn a_key_opened_in_a_dropped_line_stays_redacted() {
    let mut child = tokio::process::Command::new("/bin/sh")
        .args([
            "-c",
            "{ i=0; while [ $i -lt 80 ]; do echo \"line $i\"; i=$((i+1)); done; \
             echo '-----BEGIN PRIVATE KEY-----'; sleep 1.2; \
             echo 'bGF0ZWtleWJvZHk='; echo '-----END PRIVATE KEY-----'; echo ready; } >&2",
        ])
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("stderr fixture");
    let diagnostics = super::StdioDiagnostics::default();
    super::forward_upstream_stderr(
        child.stderr.take(),
        "rate-capped-stderr-fixture".into(),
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
    .expect("last line retained");
    assert!(!retained.contains("BEGIN PRIVATE"), "{retained}");
    assert!(!retained.contains("bGF0ZWtleWJvZHk"), "{retained}");
}
