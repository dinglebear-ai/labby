use super::*;

fn assert_masks(cases: &[&str]) {
    for text in cases {
        let line = redact_line(text, &[]).0;
        assert!(!line.contains("NOTREAL"), "{text}\n-> {line}");
        assert!(line.contains(MASK), "{text}\n-> {line}");
        // Masking twice changes nothing.
        assert_eq!(redact_line(&line, &[]).0, line, "{text}");
    }
}

#[test]
fn token_shapes_are_masked_wherever_they_stand() {
    assert_masks(&[
        "run with `sk-ant-oat01-NOTREAL1`",
        "run with `sk-NOTREAL1`",
        "(see=<sk-ant-api03-NOTREAL1>)",
        "https://h.example/v1/sk-ant-oat01-NOTREAL1/models",
        "line\\nghp_NOTREAL1",
        "\u{1b}[33msk-ant-oat01-NOTREAL1\u{1b}[0m",
        concat!("using gl", "pat-NOTREAL1 here"),
        concat!("id AK", "IANOTREALNOTREAL1"),
        concat!("(AI", "zaNOTREALNOTREALNOTREALNOTREAL)"),
        concat!(
            "x: -----BEGIN RSA PRIVATE",
            " KEY-----\\nNOTREAL\\n-----END RSA PRIVATE",
            " KEY----- end"
        ),
    ]);
}

#[test]
fn option_values_are_masked() {
    assert_masks(&[
        "spawn cli --token NOTREAL1 --verbose",
        "cli --api-key 'NOTREAL one two'",
        "cli --password=NOTREAL,a&b",
        "args [ '--token', 'NOTREAL1' ]",
        r#"args ["--access-token","NOTREAL1"]"#,
        r#"{"args":["--token","NOTREAL1","x"]}"#,
        "cli '--token' 'NOTREAL1'",
    ]);
    let line = redact_text("cli --token abc --model sonnet");
    assert_eq!(line, "cli --token [redacted] --model sonnet");
    let (line, _) = redact_line(r#"["--token","--model","sonnet"]"#, &[]);
    assert_eq!(line, r#"["--token","--model","sonnet"]"#);
}

#[test]
fn name_and_value_pairs_are_masked_inside_text() {
    assert_masks(&[
        r#"env {"name":"GITHUB_TOKEN","value":"NOTREAL1"}"#,
        r#"env {"value":"NOTREAL1","name":"GITHUB_TOKEN"}"#,
        r#"env {"name":"GITHUB_TOKEN","type":"text","value":"NOTREAL \" 1"}"#,
        r#"env {\"name\":\"GITHUB_TOKEN\",\"value\":\"NOTREAL1\"}"#,
        r#"EnvVariable { name: "GITHUB_TOKEN", value: Some("NOTREAL one") }"#,
        "[{'name': 'X-Api-Key', 'value': 'NOTREAL one'}]",
        r#"{"env":[{"name":"CLAUDE_CODE_OAUTH_TOKEN","value":"NOTREAL1"}]}"#,
        r#"{"message":"bad {\"name\":\"GITHUB_TOKEN\",\"value\":\"NOTREAL1\"}"}"#,
    ]);
    let text = r#"env [{"name":"GITHUB_TOKEN"},{"name":"MODE","value":"fast one"}]"#;
    assert_eq!(redact_text(text), text);
}

#[test]
fn url_sign_ins_and_query_tokens_are_masked() {
    assert_masks(&[
        "clone https://user:NOTREAL1@git.example/x",
        "clone https://NOTREALNOTREAL123@git.example/x",
        "db postgres://u:NOTREAL#@1@db.example/x",
        "get https://h.example/cb?a=1&access_token=NOTREAL1&page=2",
        "get https://h.example/cb?key=NOTREAL1",
    ]);
    assert_eq!(
        redact_text("get https://u:p@h.example/cb?access_token=abc&page=2"),
        "get https://[redacted]@h.example/cb?access_token=[redacted]&page=2"
    );
}

#[test]
fn secret_fields_are_masked_whole() {
    assert_masks(&[
        r#"warn {"a":1,"token":"NOTREAL1"}"#,
        r#"warn {"password": "NOTREAL one NOTREAL"}"#,
        "opts,accessToken=NOTREAL1",
        "token=token-NOTREAL",
        "config.secret = NOTREAL1",
        "x-Authorization: Bearer NOTREAL1",
        r#"curl -H "Authorization: Bearer NOTREAL1" h"#,
        "Set-Cookie: a=NOTREAL; b=NOTREAL",
        r#"{"headers":{"authorization":["Bearer NOTREAL1"]}}"#,
    ]);
    assert_eq!(redact_text("token=t"), "token=[redacted]");
}

#[test]
fn ordinary_text_stays_readable() {
    for text in [
        "at 2026-12-25T17:48:02Z commit 4124ac27d0b1e5f6a7980c1d2e3f405162738495 pushed",
        "session 018f3c5e-7b1a-7c3d-9e2f-0a1b2c3d4e5f toolu_01AbCdEfGhIjKl done",
        "open /usr/lib/node_modules/@scope/pkg/dist/index.js:12:34",
        "get https://registry.example:443/@scope/pkg?page=2&sort=name",
        "clone ssh://git@git.example/x.git",
        "Error: option '--token <value>' argument missing",
        "use --token to sign in, --max-tokens 4096 --sort-key name",
        "Unexpected token < in JSON at position 0",
        "used 1200 tokens; risk-free disk-usage-report-2026 task-list-of-today",
        "ran npm_config_registry and hf_hub_download, ls ~/src",
        r#"{"model":"sonnet","path":"/srv/app/x.rs","name":"build","value":"release"}"#,
        "tool {name: 'build', value: 'release'}, retry 2/3",
        "mail jane@example.com about src/lib.rs#L10",
    ] {
        assert_eq!(redact_text(text), text);
    }
}

/// Odd input is read once, however its quotes and keys nest.
#[test]
fn long_odd_lines_take_no_longer_than_plain_ones() {
    let size = 1 << 20;
    let parts = [
        "a",
        "a ",
        "é",
        "\\",
        "value=\"",
        "value:'x",
        "name=\"",
        "name=",
        "value=",
        "token=",
        "--token ",
        "--token,",
        "--token ./",
        "token=/etc/",
        "token=[",
        "key:Some(\\\"",
        "value=\\\"name=x",
        "name:TOKEN,value:",
        "://a:",
        "eyJ",
        "-----BEGIN PRIVATE KEY-----",
    ];
    for part in parts {
        let text = part.repeat(size / part.len());
        let started = std::time::Instant::now();
        redact_text(&text);
        let took = started.elapsed();
        assert!(took.as_secs() < 30, "{part}: {took:?}");
    }
    let (line, cut) = redact_line(&"é".repeat(MAX_LINE_BYTES), &[]);
    assert!(cut);
    assert_eq!(line.chars().count(), MAX_LINE_CHARS);
    // The cut is told, also where the mask leaves a short line.
    let (line, cut) = redact_line(&format!("token={}", "a".repeat(MAX_LINE_BYTES)), &[]);
    assert_eq!((line.as_str(), cut), ("token=[redacted]", true));
}
