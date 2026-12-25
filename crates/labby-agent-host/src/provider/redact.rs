//! Redaction for adapter stderr and error text before it reaches clients.
//!
//! Ported in spirit from the retired runtime's `redact_provider_stderr_line`
//! and `sanitize_provider_error`. `scan` first masks the secrets it finds
//! anywhere in the text: values of secret keys and options, `name` and `value`
//! pairs, sign-ins and tokens in URLs, and words with the form of a known
//! token. Then bearer tokens, IPv4 endpoints, home-directory paths and what
//! follows a key-like word are masked word by word. Chat content is never
//! redacted; only process diagnostics are.

mod scan;

use serde_json::Value;

/// What stands in place of a secret.
const MASK: &str = "[redacted]";

/// Longest text that is looked at for one line, in bytes: the limit of a
/// stderr line, and far more than is shown.
const MAX_LINE_BYTES: usize = 64 << 10;

/// Longest stderr line passed on, in characters.
pub(super) const MAX_LINE_CHARS: usize = 2_048;

const SECRET_KEY_PARTS: &[&str] = &[
    "token",
    "secret",
    "password",
    "passwd",
    "apikey",
    "api_key",
    "auth",
    "cookie",
    "credential",
    "key",
];
const SECRET_PREFIXES: &[&str] = &["sk-", "sk_", "ghp_", "gho_", "github_pat_", "xox", "eyJ"];

/// The text with none of `secrets` in it.
fn without(text: &str, secrets: &[String]) -> String {
    let secrets = secrets.iter().filter(|secret| !secret.is_empty());
    secrets.fold(text.to_owned(), |text, secret| {
        text.replace(secret.as_str(), "[redacted]")
    })
}

/// Shortest secret that is taken out of what an agent shows; a shorter one
/// would take out words.
const MIN_SHOWN_SECRET: usize = 8;

/// The ids that messages go by.
const IDS: [&str; 5] = [
    "sessionId",
    "toolCallId",
    "requestId",
    "messageId",
    "connectionId",
];

/// Fields that hold a tool's own data, where no name says that it is an id.
const TOOL_DATA: [&str; 3] = ["rawInput", "rawOutput", "arguments"];

/// Take `secrets` out of what an agent shows, and change nothing else. `IDS`
/// stay, as messages go by them.
pub(super) fn hide(value: &mut Value, secrets: &[String]) {
    hide_in(value, secrets, false);
}

fn hide_in(value: &mut Value, secrets: &[String], tool_data: bool) {
    let shows = |text: &str| {
        let mut long = secrets.iter().filter(|it| it.len() >= MIN_SHOWN_SECRET);
        long.any(|secret| text.contains(secret.as_str()))
    };
    match value {
        Value::String(text) if shows(text) => *text = without(text, secrets),
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| hide_in(item, secrets, tool_data)),
        Value::Object(object) => {
            if object.keys().any(|key| shows(key)) {
                let fields = std::mem::take(object).into_iter();
                object.extend(fields.map(|(key, field)| {
                    let key = if shows(&key) {
                        without(&key, secrets)
                    } else {
                        key
                    };
                    (key, field)
                }));
            }
            for (key, field) in object.iter_mut() {
                if tool_data || !IDS.contains(&key.as_str()) {
                    hide_in(
                        field,
                        secrets,
                        tool_data || TOOL_DATA.contains(&key.as_str()),
                    );
                }
            }
        }
        _ => {}
    }
}

/// Redacts the lines of one stream, where a private key spans several.
pub(super) struct Lines<'a> {
    secrets: &'a [String],
    in_key: bool,
}

impl<'a> Lines<'a> {
    pub(super) fn new(secrets: &'a [String]) -> Self {
        Self {
            secrets,
            in_key: false,
        }
    }

    /// `redact_line`, with the body of a key that an earlier line started
    /// masked too. The first line that is no part of a key ends it.
    pub(super) fn redact(&mut self, line: &str) -> (String, bool) {
        let body = if self.in_key {
            scan::key_body(line)
        } else {
            None
        };
        self.in_key = body.is_some() || scan::leaves_key_open(line);
        match body.filter(|body| !body.is_empty()) {
            Some(body) => redact_line(&format!("{}{MASK}", &line[..body.start]), self.secrets),
            None => redact_line(line, self.secrets),
        }
    }
}

/// Redact one stderr line and cap its length. The flag says whether it was cut.
fn redact_line(line: &str, secrets: &[String]) -> (String, bool) {
    let mut cut = false;
    // A JSON diagnostic line is redacted field by field, by its key names.
    let redacted = match serde_json::from_str::<Value>(line) {
        Ok(mut value @ (Value::Object(_) | Value::Array(_))) => {
            redact_value(&mut value, secrets);
            value.to_string()
        }
        _ => {
            let text = without(line, secrets);
            let end = text.floor_char_boundary(MAX_LINE_BYTES);
            cut = end < text.len();
            redact_text(&text[..end])
        }
    };
    if redacted.chars().count() <= MAX_LINE_CHARS {
        return (redacted, cut);
    }
    (redacted.chars().take(MAX_LINE_CHARS).collect(), true)
}

/// Redact free text, keeping its whitespace layout.
pub(super) fn redact_text(text: &str) -> String {
    let text = scan::mask(text);
    let mut out = String::with_capacity(text.len());
    let mut after_bearer = false;
    let mut word = String::new();
    for ch in text.chars() {
        if ch.is_whitespace() {
            flush_word(&mut out, &mut word, &mut after_bearer);
            out.push(ch);
        } else {
            word.push(ch);
        }
    }
    flush_word(&mut out, &mut word, &mut after_bearer);
    out
}

/// Redact every string inside a JSON value, such as an adapter error object.
pub(super) fn redact_value(value: &mut Value, secrets: &[String]) {
    match value {
        Value::String(text) => *text = redact_text(&without(text, secrets)),
        Value::Array(items) => {
            // An argument list: an option's value is the next argument.
            let mut after_option = false;
            for item in items {
                let option = item.as_str().is_some_and(scan::is_secret_option);
                if after_option
                    && let Value::String(text) = item
                    && !text.starts_with("--")
                {
                    *text = MASK.to_owned();
                } else {
                    redact_value(item, secrets);
                }
                after_option = option;
            }
        }
        Value::Object(object) => {
            // ACP's form of a header or variable: `{"name": …, "value": …}`.
            let secret = object.get("name").and_then(Value::as_str);
            if secret.is_some_and(is_secret_key)
                && let Some(value) = object.get_mut("value")
            {
                *value = Value::String(MASK.to_owned());
            }
            if object.keys().any(|key| scan::holds_token(key)) {
                let fields = std::mem::take(object).into_iter();
                object.extend(fields.map(|(key, field)| (scan::mask(&key), field)));
            }
            for (key, field) in object.iter_mut() {
                let list = matches!(field, Value::Array(_)) && scan::names_secret(key);
                if list
                    || is_secret_key(key) && matches!(field, Value::String(_) | Value::Number(_))
                {
                    *field = Value::String(MASK.to_owned());
                } else {
                    redact_value(field, secrets);
                }
            }
        }
        _ => {}
    }
}

fn flush_word(out: &mut String, word: &mut String, after_bearer: &mut bool) {
    if word.is_empty() {
        return;
    }
    if std::mem::take(after_bearer) {
        out.push_str(if is_masked(word) { word } else { MASK });
        // `Authorization: Bearer <token>`: the token follows the scheme.
        *after_bearer = is_scheme(word);
    } else {
        out.push_str(&redact_word(word));
        *after_bearer = is_scheme(word) || names_secret_without_value(word);
    }
    word.clear();
}

/// `Bearer`, `'Basic` and the like: the token is the next word.
fn is_scheme(word: &str) -> bool {
    let word = word.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    word.eq_ignore_ascii_case("bearer") || word.eq_ignore_ascii_case("basic")
}

/// A word such as `"password":` or `token=` whose value is the next word.
fn names_secret_without_value(word: &str) -> bool {
    let trimmed = word.trim_matches(|c: char| matches!(c, '{' | ',' | ' '));
    let Some(key) = trimmed
        .strip_suffix(':')
        .or_else(|| trimmed.strip_suffix('='))
    else {
        return false;
    };
    is_secret_key(key.trim_matches(|c: char| matches!(c, '"' | '\'')))
}

/// Quotes and brackets around a word.
fn is_wrapping(c: char) -> bool {
    matches!(
        c,
        '"' | '\'' | '`' | ',' | ';' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>'
    )
}

/// The word is the mask and nothing else.
fn is_masked(word: &str) -> bool {
    word.contains(MASK) && word.trim_matches(is_wrapping) == MASK.trim_matches(is_wrapping)
}

fn redact_word(word: &str) -> String {
    let end = word.trim_end_matches(is_wrapping).len();
    let trimmed = word[..end].trim_start_matches(is_wrapping);
    // Of `trimmed`, the last `tail` bytes give way to `mask`.
    let masked = |tail: &str, mask: &str| {
        let start = end - tail.len();
        if is_masked(&word[start..]) {
            return word.to_owned();
        }
        format!("{}{mask}{}", &word[..start], &word[end..])
    };
    if let Some((key, value)) = trimmed.split_once(['=', ':'])
        && !value.is_empty()
        && !value.starts_with('/')
        && is_secret_key(key)
        && !is_place(key, value)
    {
        return masked(value, MASK);
    }
    let bare = trimmed.split_once('=').map_or(trimmed, |(_, value)| value);
    if SECRET_PREFIXES
        .iter()
        .any(|prefix| bare.starts_with(prefix))
        && bare.len() > 8
    {
        return masked(bare, MASK);
    }
    if is_ipv4_endpoint(bare) {
        return masked(bare, "[redacted-ip]");
    }
    for root in ["/home/", "/Users/", "/root/", "/root"] {
        if let Some(start) = word.find(root) {
            let mut masked = word[..start].to_owned();
            masked.push_str("[path]");
            let tail = &word[start..];
            if let Some(end) = tail.find(['"', '\'']) {
                masked.push_str(&tail[end..]);
            }
            return masked;
        }
    }
    word.to_owned()
}

/// `src/token.rs:12:4`: a line of a file, and maybe its column.
fn is_place(file: &str, at: &str) -> bool {
    let extension = file.rsplit_once('.').map_or("", |(_, end)| end);
    (1..=4).contains(&extension.len())
        && extension.bytes().all(|b| b.is_ascii_alphanumeric())
        && file.contains('/')
        && at
            .trim_end_matches(':')
            .split(':')
            .all(|part| part.len() <= 6 && part.bytes().all(|b| b.is_ascii_digit()))
}

fn is_secret_key(key: &str) -> bool {
    let key = key.trim_start_matches('-').to_ascii_lowercase();
    !key.is_empty() && key.len() <= 48 && SECRET_KEY_PARTS.iter().any(|part| key.contains(part))
}

fn is_ipv4_endpoint(word: &str) -> bool {
    let host = word.rsplit_once(':').map_or(word, |(host, port)| {
        if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) {
            host
        } else {
            word
        }
    });
    let host = host.rsplit_once("//").map_or(host, |(_, rest)| rest);
    let parts: Vec<&str> = host.split('.').collect();
    parts.len() == 4
        && parts.iter().all(|part| {
            !part.is_empty() && part.len() <= 3 && part.bytes().all(|b| b.is_ascii_digit())
        })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn hides_a_sign_in_and_nothing_else() {
        let secrets = ["made-up-token-1".to_owned(), "abc".to_owned()];
        let mut said = serde_json::json!({"sessionId": "made-up-token-1", "update": {
            "content": [{"text": "env: made-up-token-1, abc", "key": "kept"}]}});
        hide(&mut said, &secrets);
        assert_eq!(said["sessionId"], "made-up-token-1");
        assert_eq!(said["update"]["content"][0]["key"], "kept");
        assert_eq!(
            said["update"]["content"][0]["text"],
            "env: [redacted], [redacted]"
        );
        // A tool's own data has no ids that messages go by.
        let mut tool = serde_json::json!({"optionId": "made-up-token-1", "rawInput": {
            "sessionId": "made-up-token-1", "made-up-token-1": {"accessKeyId": "made-up-token-1"}}});
        hide(&mut tool, &secrets);
        assert!(!tool.to_string().contains("made-up-token-1"), "{tool}");
        let mut word = serde_json::json!("abc");
        hide(&mut word, &secrets);
        assert_eq!(word, "abc");
    }

    #[test]
    fn masks_secrets_endpoints_and_home_paths() {
        let (line, cut) = redact_line(
            "auth failed token=abc123 Authorization: Bearer xyz at 10.0.0.5:8080 in /home/alice/project/x.rs",
            &[],
        );
        assert!(!cut);
        assert!(!line.contains("abc123"), "{line}");
        assert!(!line.contains("xyz"), "{line}");
        assert!(!line.contains("10.0.0.5"), "{line}");
        assert!(!line.contains("alice"), "{line}");
        assert!(line.starts_with("auth failed token=[redacted]"), "{line}");
    }

    #[test]
    fn masks_key_shaped_words() {
        let line = redact_text("using sk-ant-oat01-notreal and eyJhbGciOiJIUzI1NiJ9.e30.x");
        assert_eq!(line, "using [redacted] and [redacted]");
    }

    #[test]
    fn leaves_plain_diagnostics_alone() {
        let text = "Warning: model fallback to sonnet (rate limited), retry 2/3";
        assert_eq!(redact_text(text), text);
        assert_eq!(redact_text("version 1.2.3.4"), "version [redacted-ip]");
    }

    #[test]
    fn json_and_spaced_secret_fields_are_masked() {
        let (line, _) = redact_line(r#"{"password": "hunter22", "detail": "ok"}"#, &[]);
        assert!(!line.contains("hunter22"), "{line}");
        assert!(line.contains("\"detail\":\"ok\""), "{line}");
        let text = redact_text(r#"warn {"password": "hunter22"} token= abc123"#);
        assert!(
            !text.contains("hunter22") && !text.contains("abc123"),
            "{text}"
        );
    }

    #[test]
    fn headers_are_masked_in_every_form() {
        let line = redact_text("{ name: 'Authorization', value: 'Bearer abc123' }");
        assert!(!line.contains("abc123"), "{line}");
        let (line, _) = redact_line(
            r#"{"headers":[{"name":"X-Api-Key","value":"abc123"}]}"#,
            &[],
        );
        assert!(!line.contains("abc123"), "{line}");
        assert!(line.contains("X-Api-Key"), "{line}");
    }

    #[test]
    fn long_lines_are_cut() {
        let (line, cut) = redact_line(&"a".repeat(MAX_LINE_CHARS + 10), &[]);
        assert!(cut);
        assert_eq!(line.chars().count(), MAX_LINE_CHARS);
    }

    #[test]
    fn redacts_strings_inside_json() {
        let mut error = serde_json::json!({ "code": -1, "message": "bad key=abcdef", "data": ["/Users/bob/x"] });
        redact_value(&mut error, &[]);
        assert_eq!(error["message"], "bad key=[redacted]");
        assert_eq!(error["data"][0], "[path]");
        let mut structured =
            serde_json::json!({ "data": { "password": "hunter22", "apiKey": 42, "detail": "ok" } });
        redact_value(&mut structured, &[]);
        assert_eq!(structured["data"]["password"], "[redacted]");
        assert_eq!(structured["data"]["apiKey"], "[redacted]");
        assert_eq!(structured["data"]["detail"], "ok");
    }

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
            "log:sk-NOTREALNOTREALNOTREAL1",
            r#"{"tokens":{"sk-ant-oat01-NOTREAL1":"ok"}}"#,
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
            "clone https://u:NOTREAL@h/x",
            "clone https://NOTREAL@git.example/x",
            "clone https://u:NOTREAL/a/1@git.example/x",
            "clone https://u:12NOTREAL/1@git.example/x",
            "clone https://NOTREALNOTREAL123@git.example/x",
            "db postgres://u:NOTREAL#@1@db.example/x",
            "get https://h.example/cb?a=1&access_token=NOTREAL1&page=2",
            "get https://h.example/cb?key=NOTREAL1",
        ]);
        assert_eq!(
            redact_text("get https://u:p@h.example/cb?access_token=abc&page=2"),
            "get https://[redacted]@h.example/cb?access_token=[redacted]&page=2"
        );
        assert_eq!(
            redact_text("get https://u:p/w@h.example/@scope/pkg"),
            "get https://[redacted]@h.example/@scope/pkg"
        );
    }

    #[test]
    fn a_private_key_over_several_lines_is_masked() {
        let long = "NOTREAL+/".repeat(7);
        let mut lines = Lines::new(&[]);
        let mut redact = |line: &str| lines.redact(line).0;
        assert_eq!(redact("NOTREAL"), "NOTREAL");
        let begin = concat!("bad key -----BEGIN RSA PRIVATE", " KEY-----");
        assert_eq!(redact(begin), "bad key [redacted]");
        let header = "Proc-Type: 4,ENCRYPTED";
        assert_eq!(redact(header), header);
        assert_eq!(redact(&long), MASK);
        assert_eq!(redact(&format!("  [err] {long}\r")), "  [err] [redacted]");
        assert_eq!(redact("NOTREAL=="), MASK);
        redact(concat!("-----END RSA PRIVATE", " KEY-----"));
        assert_eq!(redact("NOTREAL"), "NOTREAL");
        // A key that never ends hides no more than what looks like it.
        redact(begin);
        assert_eq!(redact("could not start: é"), "could not start: é");
        assert_eq!(redact("NOTREAL"), "NOTREAL");
        // Whole on one line, it leaves nothing open.
        redact(&format!(
            "{begin}x{}",
            concat!("-----END PRIVATE", " KEY-----")
        ));
        assert_eq!(redact("NOTREAL"), "NOTREAL");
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
            "at parse (/usr/lib/auth/token.js:1:2), src/key.rs:12:4: error",
            "clone ssh://git@git.example/x.git",
            "get http://localhost:3000/@vite/client and http://h:80/x?to=a@b.example",
            "get http://[::1]:3000/@vite/client",
            "get file:///srv/a:b/@scope/x",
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

    /// A sign-in of a client can look like any word.
    #[test]
    fn what_an_agent_was_given_is_never_shown() {
        let given = ["opal-heron".to_owned(), String::new()];
        let (line, _) = redact_line("refused: opal-heron is no login", &given);
        assert_eq!(line, "refused: [redacted] is no login");
        let mut error = json!({"message": "bad opal-heron", "data": ["opal-heron"]});
        redact_value(&mut error, &given);
        assert_eq!(
            error,
            json!({"message": "bad [redacted]", "data": ["[redacted]"]})
        );
    }
}
