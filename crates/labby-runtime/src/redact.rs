#![allow(dead_code)]

//! Surface-neutral redaction helpers for logs and observability.
//!
//! This module is the charter home for all redaction/sanitization helpers:
//! sensitive-key masking, URL/stdio-arg redaction, secret-like-segment
//! redaction, model-facing text sanitization, and JSON-tree trace redaction.
//! `crate::agent_error` re-exports the sanitize/secret helpers for existing
//! import paths.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};
use url::Url;

/// Best-effort patterns for common secret shapes: provider API keys, JWTs,
/// Tailscale auth keys, `Bearer` authorization values, PEM private-key blocks,
/// and URL-embedded credentials (`scheme://user:pass@`).
///
/// A URL login may leave the user name empty (`redis://:pass@host`) and may
/// hold an unescaped `@`; the last `@` before the host ends it. The part after
/// the first `@` stops at a quote, backslash, `?` or `#`, so a query string or
/// the next field of compact JSON is not taken for more of the login.
///
/// This is defense-in-depth, not a guarantee. Novel or provider-specific token
/// formats pass through unrecognized, and a PEM body split across lines is only
/// caught from its `-----BEGIN` header onward. Never treat text that survived
/// this filter as safe to echo verbatim; avoid placing secrets in error text in
/// the first place.
static SECRET_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:sk-[A-Za-z0-9_-]{20,}|ghp_[A-Za-z0-9]{36}|github_pat_[A-Za-z0-9_]{82}|glpat-[A-Za-z0-9_-]{20}|xox[bp]-[A-Za-z0-9-]+|tskey-[A-Za-z0-9-]+|eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}|(?i:bearer)[ \t]+[A-Za-z0-9._~+/-]{8,}=*|(?i:basic)[ \t]+[A-Za-z0-9+/]{8,}={0,2}|-----BEGIN[A-Z ]*PRIVATE KEY-----[\s\S]*?(?:-----END[A-Z ]*PRIVATE KEY-----|$)|[A-Za-z][A-Za-z0-9+.-]*://[^/\s:@]*(?:@[^/\s:@\x22\\?#]*)*:[^/\s@]+@(?:[^/\s@\x22\\?#]*@)*)",
    )
    .expect("secret regex is valid")
});

/// Marker appended by [`sanitize_error_text`] when the length cap or the
/// bounded inspection window dropped input.
pub const SANITIZE_TRUNCATION_MARKER: &str = " …[truncated]";

/// Slice `input` to a bounded inspection window BEFORE the retain / replace /
/// redact passes run, so a multi-megabyte upstream payload cannot force
/// several full-string passes whose output is then discarded by the final
/// character cap (amplification DoS). A `char` is at most four bytes, so a
/// window of `max_len * 4` bytes always contains at least `max_len` characters
/// when the input has them. The cut respects UTF-8 char boundaries.
fn bounded_window(input: &str, max_len: usize) -> &str {
    let cap = max_len.saturating_mul(4);
    if input.len() <= cap {
        return input;
    }
    let mut end = cap;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    &input[..end]
}

/// Sanitize a single log line, redact secret-shaped text, and cap its length.
#[must_use]
pub fn sanitize_log_text(input: &str, max_len: usize) -> String {
    sanitize_log_line(input, max_len).0
}

/// Shared single-line sanitizer. Returns the sanitized text plus whether the
/// window or the character cap dropped input, so multi-line callers can append
/// a truncation marker without recounting characters.
fn sanitize_log_line(input: &str, max_len: usize) -> (String, bool) {
    let window = bounded_window(input, max_len);
    let mut sanitized = window.to_string();
    sanitized.retain(|ch| {
        !matches!(
            ch,
            '\u{0000}'..='\u{001F}'
                | '\u{007F}'..='\u{009F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
        )
    });
    for marker in ["<system>", "[INST]", "###", "<<"] {
        sanitized = sanitized.replace(marker, "");
    }
    let redacted = redact_secret_like_segments(&sanitized);
    let mut chars = redacted.chars();
    let output: String = chars.by_ref().take(max_len).collect();
    let capped = chars.next().is_some() || window.len() < input.len();
    (output, capped)
}

/// Sanitize multiline model-facing diagnostics while preserving line breaks.
///
/// When the character cap (or the bounded inspection window) drops input, the
/// output ends with [`SANITIZE_TRUNCATION_MARKER`] so downstream readers know
/// evidence was cut rather than complete.
#[must_use]
pub fn sanitize_error_text(input: &str, max_len: usize) -> String {
    let window = bounded_window(input, max_len);
    let mut truncated = window.len() < input.len();
    let mut output = String::new();
    // Running character count instead of an O(n²) `output.chars().count()`
    // recount per line.
    let mut output_chars = 0usize;
    let mut lines = window.lines().peekable();
    let mut first = true;
    while let Some(line) = lines.next() {
        if !first {
            output.push('\n');
            output_chars += 1;
        }
        first = false;
        let (sanitized, capped) = sanitize_log_line(line, max_len);
        truncated |= capped;
        output_chars += sanitized.chars().count();
        output.push_str(&sanitized);
        if output_chars >= max_len {
            truncated |= output_chars > max_len || lines.peek().is_some();
            break;
        }
    }
    let mut output: String = output.chars().take(max_len).collect();
    if truncated {
        output.push_str(SANITIZE_TRUNCATION_MARKER);
    }
    output
}

/// Neutralize and bound human-readable text received from an upstream catalog.
#[must_use]
pub fn sanitize_tool_text(input: &str, max_len: usize) -> String {
    let mut sanitized = input.to_string();
    sanitized.retain(|ch| {
        !matches!(
            ch,
            '\u{0000}'..='\u{001F}'
                | '\u{007F}'..='\u{009F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
        )
    });
    for marker in ["<system>", "[INST]", "###", "<<"] {
        sanitized = sanitized.replace(marker, "");
    }
    redact_secret_like_segments(&sanitized)
        .chars()
        .take(max_len)
        .collect()
}

/// Redact secret-shaped tokens from free-form text.
///
/// First pass: whitespace-split prefix heuristic (fast path for standalone
/// tokens). Second pass: `SECRET_REGEX` catches embedded secrets (e.g.
/// header values, `Bearer` tokens, PEM blocks, URL credentials).
///
/// The `tskey-` prefix (Tailscale auth keys) was folded in from the setup
/// dispatch copies when they were consolidated onto this helper.
#[must_use]
pub fn redact_secret_like_segments(input: &str) -> String {
    let after_split = input
        .split_whitespace()
        .map(|segment| {
            let looks_secret = segment.starts_with("sk-")
                || segment.starts_with("ghp_")
                || segment.starts_with("github_pat_")
                || segment.starts_with("glpat-")
                || segment.starts_with("xoxb-")
                || segment.starts_with("xoxp-")
                || segment.starts_with("tskey-")
                || looks_like_jwt(segment);
            if looks_secret {
                "[REDACTED]".to_string()
            } else {
                segment.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    SECRET_REGEX
        .replace_all(&after_split, "[REDACTED]")
        .into_owned()
}

/// Returns `true` only for fields whose values are credentials or directly
/// secret-bearing authentication material.
///
/// Operational metadata such as hostnames, IPs, filesystem paths, tool names,
/// runtime/session/terminal identifiers, idempotency keys, and arbitrary
/// `*_key` fields is intentionally preserved. Redaction is field-aware first;
/// free-form pattern matching is only a defense-in-depth backstop for
/// high-confidence credential formats.
///
/// Generic `code` is deliberately NOT sensitive: it commonly means error code
/// or source code and hiding it destroys diagnostics. OAuth/authentication paths
/// must name their exchangeable value explicitly (`authorization_code`,
/// `oauth_code`, etc.) or redact it at that domain boundary. Credential-key
/// suffixes stay narrow and explicit rather than treating every field ending in
/// `_key` as secret.
pub fn is_sensitive_key(key: &str) -> bool {
    let normalized = key.to_ascii_lowercase().replace('-', "_");

    matches!(
        normalized.as_str(),
        "token"
            | "access_token"
            | "id_token"
            | "refresh_token"
            | "apikey"
            | "api_key"
            | "password"
            | "passwd"
            | "secret"
            | "client_secret"
            | "authorization"
            | "bearer"
            | "cookie"
            | "authorization_code"
            | "oauth_code"
            | "private_key"
            | "secret_key"
            | "service_key"
            | "auth_key"
            | "authkey"
            | "auth_header"
            | "credential"
            | "session_cookie"
            | "browser_session_cookie"
            | "secret_access_key"
            // Write-only gateway credential params (`gateway.add`/`update`).
            | "bearer_token_value"
            | "secret_env_values"
    ) || normalized.ends_with("_token")
        || normalized.ends_with("_secret")
        || normalized.ends_with("_password")
        || normalized.ends_with("_api_key")
        || normalized.ends_with("_private_key")
        || normalized.ends_with("_secret_key")
        || normalized.ends_with("_auth_key")
        || normalized.ends_with("_authkey")
        || normalized.ends_with("_auth_header")
        || normalized.ends_with("_secret_access_key")
        || normalized.ends_with("_encryption_key")
        || normalized.ends_with("_signing_key")
}

/// Redact credentials and sensitive query values from a URL for logging.
pub fn redact_url(url: &str) -> String {
    match Url::parse(url) {
        Ok(parsed) => redact_parsed_url(parsed),
        Err(_) => "[invalid-url-redacted]".to_string(),
    }
}

/// Redact a single stdio argument or `KEY=value` token when its key is sensitive.
pub fn redact_stdio_value(value: &str) -> String {
    if let Some((key, _)) = value.split_once('=')
        && is_sensitive_key(key)
    {
        return format!("{key}=[redacted]");
    }

    if let Some(flag) = value.strip_prefix("--") {
        let (key, _) = flag.split_once('=').map_or((flag, ""), |(k, v)| (k, v));
        if is_sensitive_key(key) {
            return format!("--{key}=[redacted]");
        }
    }

    value.to_string()
}

/// `name=value`, `name: value`, `"name": "value"` and `--name value`, as they
/// appear inside free-form text. `flag` separators are honored only for a
/// `--name`; an unquoted value runs to the next whitespace.
static ASSIGNMENT_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?P<key>[A-Za-z0-9_-]+)(?:(?P<sep>\\*["']?\s*(?:=>|[:=])\s*)|(?P<flag>\s+))(?P<value>\\+["'].*?(?:\\+["']|$)|"(?:\\.|[^"\\])*"?|'(?:\\.|[^'\\])*'?|\S+)"#,
    )
    .expect("assignment regex is valid")
});

/// `clientSecret` and `client-secret` name the same field as `client_secret`.
fn snake_case_key(key: &str) -> String {
    let mut output = String::with_capacity(key.len() + 4);
    let mut previous_lower = false;
    for ch in key.trim_start_matches('-').chars() {
        if ch.is_ascii_uppercase() && previous_lower {
            output.push('_');
        }
        previous_lower = ch.is_ascii_lowercase() || ch.is_ascii_digit();
        output.push(if ch == '-' {
            '_'
        } else {
            ch.to_ascii_lowercase()
        });
    }
    output
}

/// Redact credentials from one free-form line, such as another program's log
/// output, keeping the rest of the line readable.
///
/// Values assigned to a credential-bearing name (see [`is_sensitive_key`]) are
/// removed wherever they appear, then secret-shaped tokens are. Like every
/// pattern filter this is best effort; it errs on the side of removing more.
#[must_use]
pub fn redact_log_line(line: &str) -> String {
    let mut output = String::with_capacity(line.len());
    let mut copied = 0;
    let mut search = 0;
    while let Some(found) = ASSIGNMENT_REGEX.captures_at(line, search) {
        let (Some(key), Some(value)) = (found.name("key"), found.name("value")) else {
            break;
        };
        let name = snake_case_key(key.as_str());
        let sensitive = is_sensitive_key(&name)
            || matches!(name.as_str(), "proxy_authorization" | "set_cookie");
        if !sensitive || (found.name("flag").is_some() && !key.as_str().starts_with("--")) {
            // The value may itself be an assignment, so resume right after the name.
            search = key.end();
            continue;
        }
        let mut end = value.end();
        if value.as_str().eq_ignore_ascii_case("[redacted]") {
            search = end;
            continue;
        }
        if !value.as_str().starts_with(['"', '\'', '\\']) {
            // An unquoted header value has several words: `Bearer <token>`,
            // `Digest a=.., b=..`, `sid=..; theme=..`.
            if name.ends_with("authorization") {
                let scheme = value.as_str().to_ascii_lowercase();
                if matches!(scheme.as_str(), "bearer" | "basic" | "token" | "apikey") {
                    let rest = &line[end..];
                    let token = rest.trim_start();
                    end += rest.len() - token.len();
                    end += token.find(char::is_whitespace).unwrap_or(token.len());
                } else if found.name("flag").is_none() {
                    end = line.len();
                }
            } else if name.ends_with("cookie") {
                end = line.len();
            }
        }
        // Keep the quotes, so structured output stays structured.
        let raw = value.as_str();
        let quote = &raw[..raw.len() - raw.trim_start_matches('\\').len()];
        let quote = match raw[quote.len()..].chars().next() {
            Some('"' | '\'') => &raw[..=quote.len()],
            _ => "",
        };
        output.push_str(&line[copied..value.start()]);
        output.push_str(quote);
        output.push_str("[redacted]");
        if raw.len() >= quote.len() * 2 && raw.ends_with(quote) {
            output.push_str(quote);
        }
        copied = end;
        search = end;
    }
    output.push_str(&line[copied..]);
    SECRET_REGEX.replace_all(&output, "[REDACTED]").into_owned()
}

/// Redact sensitive values from an argv vector while preserving non-secret arguments.
pub fn redact_stdio_args(args: &[String]) -> Vec<String> {
    let mut redacted = Vec::with_capacity(args.len());
    let mut redact_next = false;

    for arg in args {
        if redact_next {
            redacted.push("[redacted]".to_string());
            redact_next = false;
            continue;
        }

        let is_sensitive_flag = arg
            .strip_prefix("--")
            .map(|value| value.split_once('=').map_or(value, |(key, _)| key))
            .is_some_and(is_sensitive_key);

        if is_sensitive_flag && !arg.contains('=') {
            redacted.push(arg.clone());
            redact_next = true;
            continue;
        }

        redacted.push(redact_stdio_value(arg));
    }

    redacted
}

/// Redact the embedded original URI in a `lab://upstream/<name>/...` resource URI.
pub fn redact_upstream_resource_uri(uri: &str) -> String {
    let Some(rest) = uri.strip_prefix("lab://upstream/") else {
        return redact_url(uri);
    };
    let Some(slash_pos) = rest.find('/') else {
        return "lab://upstream/[redacted]".to_string();
    };
    let upstream_name = &rest[..slash_pos];
    let original_uri = &rest[slash_pos + 1..];
    // Preserve non-sensitive pagination/id query params so observability can
    // still distinguish resources; only `is_sensitive_key` entries are masked.
    let redacted_original = redact_uri_or_path(original_uri);
    format!("lab://upstream/{upstream_name}/{redacted_original}")
}

fn redact_uri_or_path(value: &str) -> String {
    if let Ok(parsed) = Url::parse(value) {
        return redact_parsed_url(parsed);
    }
    let (path, query) = match value.split_once('?') {
        // Strip any `#fragment` from BOTH the path and the query so fragment
        // content cannot survive into redacted output (under-redaction guard).
        Some((path, rest)) => (
            path.split('#').next().unwrap_or(path),
            Some(rest.split('#').next().unwrap_or(rest)),
        ),
        None => (value.split('#').next().unwrap_or(value), None),
    };
    match query.map(redact_query_pairs) {
        Some(q) if !q.is_empty() => format!("{path}?{q}"),
        _ => path.to_string(),
    }
}

fn redact_parsed_url(mut parsed: Url) -> String {
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);
    let redacted_query = parsed.query().map(redact_query_pairs);
    parsed.set_query(redacted_query.as_deref());
    parsed.set_fragment(None);
    parsed.to_string()
}

fn redact_query_pairs(query: &str) -> String {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').map_or((pair, ""), |(k, v)| (k, v));
            // URL query `code` is commonly an OAuth authorization code and is
            // exchangeable for tokens. Keep generic JSON/log fields named
            // `code` visible, but treat this URL-specific shape as secret.
            if is_sensitive_key(key) || key.eq_ignore_ascii_case("code") {
                format!("{key}=[redacted]")
            } else if value.is_empty() {
                key.to_string()
            } else {
                format!("{key}={value}")
            }
        })
        .collect::<Vec<_>>()
        .join("&")
}

const TRACE_REDACTED: &str = "[redacted]";
const TRACE_TRUNCATED_STRING: &str = "[truncated]";
const TRACE_MAX_DEPTH: usize = 16;
const TRACE_MAX_COLLECTION_ITEMS: usize = 64;
const TRACE_MAX_STRING_CHARS: usize = 512;

/// Redact sensitive keys/values in a JSON tree and cap the serialized size.
///
/// Canonical implementation shared by the Code Mode trace path
/// (`labby_codemode` re-exports it for compatibility) and hosts that redact
/// journaled args/results with the same secret-key dictionary, keeping one
/// redaction implementation across storage, traces, and envelopes.
#[must_use]
pub fn redact_trace_value(value: &Value, max_bytes: usize) -> Value {
    let redacted = redact_json_value(value, 0);
    let size = serde_json::to_vec(&redacted)
        .map(|bytes| bytes.len())
        .unwrap_or(usize::MAX);
    if size <= max_bytes {
        return redacted;
    }

    json!({
        "truncated": true,
        "reason": "redacted_params_exceeded_cap",
        "original_size_bytes": size,
        "max_size_bytes": max_bytes,
    })
}

fn redact_json_value(value: &Value, depth: usize) -> Value {
    if depth >= TRACE_MAX_DEPTH {
        return json!({
            "truncated": true,
            "reason": "max_depth_exceeded",
        });
    }

    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
        Value::String(s) => Value::String(redact_json_string(s)),
        Value::Array(items) => {
            let mut out = items
                .iter()
                .take(TRACE_MAX_COLLECTION_ITEMS)
                .map(|item| redact_json_value(item, depth + 1))
                .collect::<Vec<_>>();
            if items.len() > TRACE_MAX_COLLECTION_ITEMS {
                out.push(json!({
                    "truncated": true,
                    "reason": "array_item_limit_exceeded",
                    "omitted": items.len() - TRACE_MAX_COLLECTION_ITEMS,
                }));
            }
            Value::Array(out)
        }
        Value::Object(map) => {
            let mut out = Map::new();
            for (idx, (key, child)) in map.iter().enumerate() {
                if idx >= TRACE_MAX_COLLECTION_ITEMS {
                    out.insert(
                        "_truncated".to_string(),
                        json!({
                            "reason": "object_key_limit_exceeded",
                            "omitted": map.len() - TRACE_MAX_COLLECTION_ITEMS,
                        }),
                    );
                    break;
                }
                if is_sensitive_key(key) {
                    out.insert(key.clone(), Value::String(TRACE_REDACTED.to_string()));
                } else {
                    out.insert(key.clone(), redact_json_value(child, depth + 1));
                }
            }
            Value::Object(out)
        }
    }
}

fn redact_json_string(value: &str) -> String {
    if looks_sensitive_value(value) {
        return TRACE_REDACTED.to_string();
    }

    let url_redacted = redact_url_like(value);
    truncate_trace_string(&url_redacted)
}

fn redact_url_like(value: &str) -> String {
    if value.starts_with("http://") || value.starts_with("https://") {
        return redact_url(value);
    }
    value.to_string()
}

fn truncate_trace_string(value: &str) -> String {
    let mut chars = value.chars();
    let prefix = chars
        .by_ref()
        .take(TRACE_MAX_STRING_CHARS)
        .collect::<String>();
    if chars.next().is_some() {
        format!(
            "{prefix}{TRACE_TRUNCATED_STRING} ({} chars)",
            value.chars().count()
        )
    } else {
        value.to_string()
    }
}

fn looks_sensitive_value(value: &str) -> bool {
    let trimmed = value.trim();
    let lower = trimmed.to_ascii_lowercase();

    lower.starts_with("bearer ")
        || lower.starts_with("basic ")
        || lower.contains("-----begin ")
        || lower.contains("authorization:")
        || lower.contains("cookie:")
        || looks_like_jwt(trimmed)
        || looks_like_sensitive_assignment(trimmed)
}

fn looks_like_sensitive_assignment(value: &str) -> bool {
    value.lines().any(|line| {
        let trimmed = line.trim();
        let Some((key, _)) = trimmed.split_once('=') else {
            return false;
        };
        is_sensitive_key(key.trim_start_matches("--"))
    })
}

fn looks_like_jwt(value: &str) -> bool {
    let parts = value.split('.').collect::<Vec<_>>();
    parts.len() == 3
        && parts
            .iter()
            .all(|part| part.len() >= 10 && part.chars().all(is_base64url_char))
}

fn is_base64url_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_sensitive_key_still_masks_real_secrets() {
        for key in [
            "api_key",
            "auth_token",
            "password",
            "client_secret",
            "service_api_key",
            "signing_secret_key",
            "service-key",
            "tls_private_key",
            "ssh_private_key",
            "auth_key",
            "authorization_code",
            "oauth_code",
            "oauth_encryption_key",
            "jwt_signing_key",
            "AWS_SECRET_ACCESS_KEY",
            "LAB_GW_1PASSWORD_AUTH_HEADER",
            "LABBY_TS_AUTHKEY",
            "credential",
            "browser_session_cookie",
            "bearer_token_value",
            "secret_env_values",
        ] {
            assert!(is_sensitive_key(key), "expected `{key}` to be sensitive");
        }
    }

    #[test]
    fn is_sensitive_key_allows_non_secret_key_suffixes() {
        for key in [
            "sort_key",
            "cache_key",
            "idempotency_key",
            "partition_key",
            "primary_key",
            "routing_key",
            "public_key",
            "session_id",
            "terminal_id",
            "runtime_id",
            "cwd",
            "hostname",
            "ip_address",
            "tool_name",
            "ssh_key_path",
            "known_hosts_path",
            "code",
            "error_code",
            "source_code",
            "AWS_ACCESS_KEY_ID",
            "AUTH_KEY_PATH",
            "GOOGLE_APPLICATION_CREDENTIALS",
            "allow_session_cookie",
        ] {
            assert!(
                !is_sensitive_key(key),
                "expected `{key}` to NOT be sensitive"
            );
        }
    }

    #[test]
    fn redaction_preserves_operational_metadata_and_opaque_non_secret_blobs() {
        let metadata = serde_json::json!({
            "hostname": "macpoo.local",
            "ip_address": "100.67.245.62",
            "upstream": "claude-macpoo",
            "tool_name": "zsh_health",
            "cwd": "/Users/jmagar/workspace/labby",
            "session_id": "runtime-session-018f",
            "terminal_id": "terminal-42",
            "routing_key": "gateway:macpoo",
            "ssh_key_path": "/home/labby/.ssh/labby-claude-macpoo",
            "known_hosts_path": "/home/labby/.ssh/known_hosts.claude-macpoo",
            "opaque_blob": "a".repeat(200),
        });
        assert_eq!(redact_trace_value(&metadata, 16 * 1024), metadata);

        let text =
            "host=macpoo.local ip=100.67.245.62 tool=zsh_health path=/Users/jmagar/workspace/labby";
        assert_eq!(redact_secret_like_segments(text), text);
    }

    #[test]
    fn redact_stdio_args_preserves_ssh_operational_arguments() {
        let args = vec![
            "-i".to_string(),
            "/home/labby/.ssh/labby-claude-macpoo".to_string(),
            "-o".to_string(),
            "UserKnownHostsFile=/home/labby/.ssh/known_hosts.claude-macpoo".to_string(),
            "jmagar@100.67.245.62".to_string(),
            "/Users/jmagar/.local/bin/zsh-tool-exec".to_string(),
            "serve".to_string(),
        ];
        assert_eq!(redact_stdio_args(&args), args);
    }

    #[test]
    fn redact_stdio_args_masks_split_form_secret_flags() {
        let args = vec![
            "npx".to_string(),
            "--api-key".to_string(),
            "super-secret".to_string(),
            "--token=abc123".to_string(),
        ];

        assert_eq!(
            redact_stdio_args(&args),
            vec![
                "npx".to_string(),
                "--api-key".to_string(),
                "[redacted]".to_string(),
                "--token=[redacted]".to_string(),
            ]
        );
    }

    #[test]
    fn redact_url_masks_credentials_and_sensitive_query_values() {
        assert_eq!(
            redact_url("http://user:pass@example.com/callback?token=secret&code=oauth-code&mode=1"),
            "http://example.com/callback?token=[redacted]&code=[redacted]&mode=1"
        );
        assert!(
            !is_sensitive_key("code"),
            "generic error/source-code fields stay observable outside URL query context"
        );
    }

    #[test]
    fn redact_upstream_resource_uri_masks_embedded_credentials() {
        assert_eq!(
            redact_upstream_resource_uri(
                "lab://upstream/demo/https://user:pass@example.com/path?token=secret"
            ),
            "lab://upstream/demo/https://example.com/path?token=[redacted]"
        );
    }

    #[test]
    fn redact_upstream_resource_uri_preserves_non_sensitive_query_params() {
        assert_eq!(
            redact_upstream_resource_uri(
                "lab://upstream/demo/https://example.com/items?page=2&limit=50"
            ),
            "lab://upstream/demo/https://example.com/items?page=2&limit=50"
        );
    }

    #[test]
    fn redact_upstream_resource_uri_mixed_query_keys() {
        assert_eq!(
            redact_upstream_resource_uri(
                "lab://upstream/demo/https://example.com/items?page=2&api_key=abc"
            ),
            "lab://upstream/demo/https://example.com/items?page=2&api_key=[redacted]"
        );
    }

    #[test]
    fn redact_upstream_resource_uri_strips_fragment_after_query() {
        // A `#fragment` following a query string must not survive into the
        // redacted output (it could carry sensitive data into logs).
        assert_eq!(
            redact_upstream_resource_uri("lab://upstream/demo/items?page=2#token=leak"),
            "lab://upstream/demo/items?page=2"
        );
    }

    // ── Sanitize / secret-like-segment helpers (moved from agent_error) ──────

    #[test]
    fn sanitize_small_input_is_unchanged() {
        let input = "line one\nline two: all clear";
        assert_eq!(sanitize_error_text(input, 4096), input);
        assert_eq!(sanitize_log_text("plain text", 4096), "plain text");
    }

    #[test]
    fn sanitize_error_text_caps_multi_megabyte_input_and_marks_truncation() {
        // 5 MiB of secret-free text; before the bounded window landed this ran
        // ~8 full passes over the whole payload before the 8 KiB cap applied.
        let input = "x".repeat(5 * 1024 * 1024);
        let output = sanitize_error_text(&input, 8 * 1024);
        assert!(output.ends_with(SANITIZE_TRUNCATION_MARKER));
        let body = output.trim_end_matches(SANITIZE_TRUNCATION_MARKER);
        assert_eq!(body.chars().count(), 8 * 1024);

        // Multi-line variant: many lines, each within cap, total far above it.
        let input = "line of text\n".repeat(1024 * 1024);
        let output = sanitize_error_text(&input, 8 * 1024);
        assert!(output.ends_with(SANITIZE_TRUNCATION_MARKER));
        assert!(output.chars().count() <= 8 * 1024 + SANITIZE_TRUNCATION_MARKER.chars().count());
    }

    #[test]
    fn sanitize_exact_cap_input_gets_no_marker() {
        let input = "y".repeat(4096);
        let output = sanitize_error_text(&input, 4096);
        assert_eq!(output, input);
    }

    #[test]
    fn redacts_basic_authorization_without_hiding_operational_text() {
        let basic = redact_secret_like_segments(
            "Authorization: Basic dXNlcjpwYXNzd29yZA== host=macpoo.local",
        );
        assert!(!basic.contains("dXNlcjpwYXNzd29yZA=="), "{basic}");
        assert!(basic.contains("[REDACTED]"));
        assert!(basic.contains("host=macpoo.local"));
    }

    #[test]
    fn redacts_bearer_pem_and_url_credentials() {
        let bearer = redact_secret_like_segments("Authorization: Bearer abcdef1234567890");
        assert!(!bearer.contains("abcdef1234567890"), "{bearer}");
        assert!(bearer.contains("[REDACTED]"));

        let pem = redact_secret_like_segments(
            "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA7\n-----END RSA PRIVATE KEY-----",
        );
        assert!(!pem.contains("MIIEowIBAAKCAQEA7"), "{pem}");
        assert!(pem.contains("[REDACTED]"));

        let url = redact_secret_like_segments("connect postgres://admin:hunter2@db.local:5432/app");
        assert!(!url.contains("hunter2"), "{url}");
        assert!(url.contains("[REDACTED]"));
        assert!(url.contains("db.local"));
    }

    #[test]
    fn redacts_url_logins_without_a_user_name_or_with_at_signs() {
        for (input, expected) in [
            (
                "redis://:only-password@cache.local:6379/0",
                "[REDACTED]cache.local:6379/0",
            ),
            (
                "postgres://admin:first@second@db.local/app",
                "[REDACTED]db.local/app",
            ),
            (
                "postgres://admin:trailing@@db.local/app",
                "[REDACTED]db.local/app",
            ),
            (
                "postgres://admin@tenant:password@db.local/app",
                "[REDACTED]db.local/app",
            ),
        ] {
            assert_eq!(redact_secret_like_segments(input), expected);
            assert_eq!(
                redact_secret_like_segments(&format!("--dsn={input} --verbose")),
                format!("--dsn={expected} --verbose")
            );
        }
    }

    #[test]
    fn url_login_redaction_stops_at_the_host() {
        for text in [
            "https://db.local:5432/users/@me",
            "ssh://git@host.local:22/repo",
            "ssh://git@host.local/repo:v1@main",
            r#"{"repo":"ssh://git@host.local","contact":"a@b.local"}"#,
        ] {
            assert_eq!(redact_secret_like_segments(text), text);
        }
        assert_eq!(
            redact_secret_like_segments("postgres://u:p@db.local?contact=a@b.local"),
            "[REDACTED]db.local?contact=a@b.local"
        );
        // Compact JSON has no spaces, so fields after a login must survive.
        assert_eq!(
            redact_secret_like_segments(
                r#"{"url":"postgres://u:p@db.local","contact":"a@b.local"}"#
            ),
            r#"{"url":"[REDACTED]db.local","contact":"a@b.local"}"#
        );
    }

    #[test]
    fn redacts_tailscale_auth_keys() {
        // `tskey-` was folded in from the setup dispatch copies when they were
        // consolidated onto this helper — both standalone and embedded forms.
        let standalone = redact_secret_like_segments("joined with tskey-auth-abc123CNTRL");
        assert!(!standalone.contains("tskey-auth"), "{standalone}");
        assert!(standalone.contains("[REDACTED]"));

        let embedded = redact_secret_like_segments("TS_AUTHKEY=tskey-auth-abc123CNTRL done");
        assert!(!embedded.contains("tskey-auth"), "{embedded}");
    }

    #[test]
    fn log_line_redaction_removes_assigned_credentials_anywhere() {
        for line in [
            "Authorization: Bearer s3cr3t-token-value",
            "< authorization: Bearer s3cr3t",
            "Authorization: Digest username=\"u\", response=\"s3cr3t\"",
            "proxy-authorization: Basic s3cr3t",
            "INFO connecting password=s3cr3t to db",
            "INFO msg: token=s3cr3t",
            "INFO password = s3cr3t",
            "level=info api_key=s3cr3t,region=us",
            "PASSWORD=s3c;r3t,s3cr3t",
            r#"{"url":"https://x.test","clientSecret":"s3cr3t with spaces"}"#,
            r#"{\"access_token\":\"s3cr3t\"}"#,
            r#"truncated {"refreshToken": "s3cr3t"#,
            r#"escaped {\"token\":\"s3cr3t"#,
            r#"{"password":"quote\"s3cr3t"}"#,
            "{'Authorization': 'Bearer s3cr3t', 'accept': '*/*'}",
            "headers: {:x_api_key=>\"s3cr3t\"}",
            "spawn server --api-key s3cr3t --verbose",
            "spawn server --token=s3cr3t",
            "GET /v1?access_token=s3cr3t HTTP/1.1",
            "Cookie: sid=s3cr3t; theme=s3cr3t",
            "Set-Cookie: sid=s3cr3t; Path=/",
            "redis://:s3cr3t@cache:6379/0",
            "postgres://app:s3cr3t@db/app",
            "GITHUB_TOKEN=s3cr3t",
            "é password=s3cr3té",
        ] {
            let redacted = redact_log_line(line);
            assert!(!redacted.contains("s3cr3t"), "{line} -> {redacted}");
            assert_eq!(
                redact_log_line(&redacted),
                redacted,
                "a second pass changes nothing"
            );
        }
    }

    #[test]
    fn log_line_redaction_keeps_ordinary_diagnostics() {
        for line in [
            "",
            "   at Object.<anonymous> (/srv/app/index.js:10:15)",
            "Error: Method not found",
            "listening on http://127.0.0.1:8080/mcp (pid=42)",
            "max_tokens=4096 sort_key=name AWS_ACCESS_KEY_ID=visible",
            "Missing environment variable GITHUB_TOKEN",
            "the token was rejected; the password is wrong",
            "ssh -i /home/labby/.ssh/key user@host: exit=255",
        ] {
            assert_eq!(redact_log_line(line), line);
        }
        assert_eq!(
            redact_log_line("host=db user=app password=x port=5432"),
            "host=db user=app password=[redacted] port=5432"
        );
        for line in [
            "Authorization: Bearer abcdefghij status=401",
            "Authorization: [redacted] status=401",
        ] {
            assert_eq!(
                redact_log_line(line),
                "Authorization: [redacted] status=401"
            );
        }
    }

    #[test]
    fn log_line_redaction_is_bounded_on_adversarial_input() {
        let started = std::time::Instant::now();
        for unit in ["a:", "a=", "\"a\":\"", "\\\"", "a ", "--a "] {
            drop(redact_log_line(&unit.repeat(2048)));
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
    }

    // ── Trace-value redaction (moved from labby-codemode trace) ──────────────

    #[test]
    fn trace_redacts_write_only_gateway_credential_params() {
        let raw = serde_json::json!({
            "spec": {"name": "figma", "secret_env": {"MODE": "LABBY_GW_FIGMA_ENV_MODE"}},
            "bearer_token_value": "fake-bearer-91c2",
            "secret_env_values": {"MODE": "fake-mode-5d10"},
        });

        let serialized = redact_trace_value(&raw, 4096).to_string();

        assert!(
            serialized.contains("LABBY_GW_FIGMA_ENV_MODE"),
            "names stay visible"
        );
        assert!(!serialized.contains("fake-bearer-91c2"));
        assert!(!serialized.contains("fake-mode-5d10"));
    }

    #[test]
    fn trace_redacts_nested_sensitive_keys_and_values() {
        let raw = serde_json::json!({
            "query": "matrix",
            "nested": {
                "authorization": "Bearer secret-token",
                "items": [
                    {"api_key": "sk-secret"},
                    "https://user:pass@example.com/path?token=secret&page=2",
                    "OPENAI_API_KEY=sk-secret"
                ]
            }
        });

        let redacted = redact_trace_value(&raw, 4096);
        let serialized = redacted.to_string();

        assert_eq!(redacted["query"], serde_json::json!("matrix"));
        assert_eq!(
            redacted["nested"]["authorization"],
            serde_json::json!(TRACE_REDACTED)
        );
        assert_eq!(
            redacted["nested"]["items"][0]["api_key"],
            serde_json::json!(TRACE_REDACTED)
        );
        assert!(
            serialized.contains("token=[redacted]"),
            "credential URL query token must be redacted: {serialized}"
        );
        assert!(!serialized.contains("secret-token"));
        assert!(!serialized.contains("sk-secret"));
        assert!(!serialized.contains("user:pass"));
    }

    #[test]
    fn trace_redacts_sensitive_key_variants() {
        let raw = serde_json::json!({
            "token": "a",
            "secret": "b",
            "authorization": "c",
            "password": "d",
            "apikey": "e",
            "api_key": "f",
            "service-api-key": "g",
            "service-key": "i",
            "cookie": "h"
        });

        let redacted = redact_trace_value(&raw, 4096);
        for key in [
            "token",
            "secret",
            "authorization",
            "password",
            "apikey",
            "api_key",
            "service-api-key",
            "service-key",
            "cookie",
        ] {
            assert_eq!(
                redacted[key],
                serde_json::json!(TRACE_REDACTED),
                "{key} must be redacted"
            );
        }
    }

    #[test]
    fn trace_caps_long_strings_and_large_objects_deterministically() {
        let long = "x".repeat(TRACE_MAX_STRING_CHARS + 100);
        let raw = serde_json::json!({
            "safe": long,
            "many": (0..200).map(|i| serde_json::json!({ "idx": i })).collect::<Vec<_>>()
        });

        let redacted = redact_trace_value(&raw, 512);
        let serialized = redacted.to_string();
        assert!(
            serialized.len() <= 512,
            "redacted params must respect byte cap, got {} bytes: {serialized}",
            serialized.len()
        );
        assert!(serialized.contains("redacted_params_exceeded_cap"));

        let string_capped = redact_trace_value(
            &serde_json::json!({"safe": "safe words ".repeat(TRACE_MAX_STRING_CHARS / 5)}),
            4096,
        );
        assert!(
            string_capped["safe"]
                .as_str()
                .expect("string")
                .contains(TRACE_TRUNCATED_STRING)
        );
    }
}
