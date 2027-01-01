//! Whether a fact holds a password, token or key.
//!
//! Memory is read back into chats, so nothing secret may go in. The check goes
//! by shape: known prefixes, sign-in headers, a name that is given a value, and
//! long strings that no person would write. It must still keep facts that only
//! talk about a secret ("the password is required") and facts that name paths.
//! Each rule takes time in proportion to the text.

use std::sync::LazyLock;

use base64::Engine as _;
use regex::Regex;

fn pattern(text: &str) -> Regex {
    #[expect(
        clippy::expect_used,
        reason = "the patterns are constants that the tests compile"
    )]
    Regex::new(text).expect("the pattern is valid")
}

/// Where a token can start: after no letter or digit, or right after a JSON
/// escape (`\n`) or a terminal's color code.
const START: &str = r"(?:^|[^A-Za-z0-9]|\\[bfnrt]|\[[\d;]{0,12}[mK])";

static PLAIN: LazyLock<Regex> = LazyLock::new(|| {
    pattern(concat!(
        r"(?i)\b(?:sk|pk|ghp|gho|ghs|glpat|xox[abpr])[-_][a-z0-9_-]{10,}",
        r"|\bbearer\s+\S{10,}",
        r"|\b(?:password|passwd|secret|token|api[_-]?key)\s*[:=]\s*\S{6,}",
        r"|-----BEGIN [a-z0-9 ]{0,40}PRIVATE KEY",
    ))
});

/// What the rules above find in plain talk: "bearer authentication", "password:
/// required" and a column such as `pk_customer_id`.
static TALK: LazyLock<Regex> = LazyLock::new(|| {
    pattern(concat!(
        r"(?i)^(?:bearer\s+(?:authentication|authorization|credentials?)",
        r"|(?:password|passwd|secret|token|api[_-]?key)\s*[:=]\s*",
        r"(?:expired|expires|managed|missing|needed|optional|provided|required|rotated|stored|unknown)",
        r"|pk_[a-z_]+)[.,;:!?)]*$",
    ))
});

static PREFIXED: LazyLock<Regex> = LazyLock::new(|| {
    pattern(&format!(
        "{START}(?:{})",
        [
            "gh[pousr]_[A-Za-z0-9]{20,}",
            r"github_pat_[A-Za-z0-9_]{20,}",
            r"lin_(?:api|oauth)_[A-Za-z_]{0,200}\d[A-Za-z0-9_]{4,}",
            "sk-(?:ant|proj|svcacct|admin|or)-[A-Za-z0-9_-]{20,}",
            "sk-[A-Za-z0-9]{32,}",
            "xox[abeprs]-[A-Za-z0-9_-]{10,}",
            "glpat-[A-Za-z0-9_-]{16,}",
            "npm_[A-Za-z0-9]{36}",
            "figd_[A-Za-z0-9_-]{20,}",
            "AIza[A-Za-z0-9_-]{35}",
            r"(?:1//0|ya29\.|GOCSPX-)[A-Za-z0-9_-]{20,}",
            "tskey-[A-Za-z0-9_-]{10,}",
            "(?:AKIA|ASIA)[A-Z0-9]{16}(?:[^A-Za-z0-9]|$)",
            r"eyJ[A-Za-z0-9_-]{6,}\.[A-Za-z0-9_-]{6,}\.",
        ]
        .join("|")
    ))
});

static AUTHORIZATION: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r#"(?i)authorization(?:\\*["'])?\s*[:=]\s*(?:\\*["'])?(?:bearer|basic|token)[ \t]+([A-Za-z0-9_.~+/-]{8,}=*)"#,
    )
});
static BASIC: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?i)\bbasic[ \t]+([A-Za-z0-9+/]{8,})={0,2}"));
/// A password in an address. An image's digest (`name:tag@sha256:…`) is none.
static ADDRESS: LazyLock<Regex> =
    LazyLock::new(|| pattern(r#"://[A-Za-z0-9_.~%+-]*:[^\s/@"'`\\$(){}<>|;&?#\[\]]+@(sha\d+:)?"#));
/// A long value that is given to a name: `"private_key": "…"`, `--token …`.
static NAMED: LazyLock<Regex> = LazyLock::new(|| {
    let name = r"(?:token|(?:api|access|secret|private)[_-]?key(?:_base)?|secret|password|passwd)";
    let quote = r#"(?:\\*["'])?"#;
    pattern(&format!(
        r"(?i)(?:{name}{quote}\s*[:=]\s*|--[a-z0-9_-]*{name}[ \t]+){quote}([A-Za-z0-9_.~+/-]{{12,}})"
    ))
});

static NAME: LazyLock<Regex> = LazyLock::new(|| {
    pattern(concat!(
        "^(?:password|passwd|passphrase|passcode|secret|token",
        "|(?:api|access|secret|private)[ _-]?key)",
    ))
});
static SIGN: LazyLock<Regex> = LazyLock::new(|| pattern(r#"^[*"'`]*\s*[:=]\s*"#));
/// What may follow "the password is" and gives no value: 1Password, a path, or
/// a description such as 6-digit or base64-encoded.
static NO_VALUE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(concat!(
        r"(?i)^(?:1password\b|~?/[a-z0-9_.-]+/",
        r"|\w+-(?:digits?|char(?:acter)?s?|bits?|bytes?|hours?|minutes?|days?|encoded",
        r"|encrypted|hashed|based|managed|signed|only)\b)",
    ))
});
static VARIABLE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^\$\{?[A-Z]+(?:_[A-Z0-9]+)*\}?(?:[^\w!@#$%^&*}]|$)"));
/// A digit or a symbol inside the value. "is required!" has none.
static GIVEN: LazyLock<Regex> = LazyLock::new(|| pattern(r"\d|[!@#$%^&*]\w"));

/// A run that could be one opaque string.
static RUN: LazyLock<Regex> = LazyLock::new(|| pattern("[A-Za-z0-9+/=_-]{40,}"));
/// One word and then words with a capital each, or a short one in capitals.
static WORDY: LazyLock<Regex> =
    LazyLock::new(|| pattern("^(?:[A-Z]?[a-z0-9]+(?:[A-Z][a-z0-9]+)*|[A-Z0-9]{1,6})?$"));

/// Whether `text` holds something that looks like a secret.
pub(crate) fn holds_secret(text: &str) -> bool {
    PLAIN
        .find_iter(text)
        .any(|found| !TALK.is_match(found.as_str()))
        || PREFIXED.is_match(text)
        || AUTHORIZATION.captures_iter(text).any(|found| {
            found[1]
                .chars()
                .any(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '=')
        })
        || basic_sign_in(text)
        || ADDRESS
            .captures_iter(text)
            .any(|found| found.get(1).is_none())
        || named_value(text)
        || given_in_words(text)
        || RUN.find_iter(text).any(|run| opaque_run(run.as_str()))
}

/// A Basic sign-in without its header's name: base64 of a user and a password.
fn basic_sign_in(text: &str) -> bool {
    let engine = base64::engine::general_purpose::STANDARD_NO_PAD;
    BASIC.captures_iter(text).any(|found| {
        // A cut-off end still shows the rest.
        let value = &found[1];
        let whole = value.len() - value.len() % 4;
        [value, &value[..whole]].iter().any(|value| {
            engine.decode(value).is_ok_and(|bytes| {
                bytes.contains(&b':') && bytes.iter().all(|byte| (b' '..=b'~').contains(byte))
            })
        })
    })
}

fn named_value(text: &str) -> bool {
    NAMED.captures_iter(text).any(|found| {
        let Some(value) = found.get(1) else {
            return false;
        };
        let after = &text[value.end()..];
        if after.starts_with(['(', '[']) || after.starts_with(":/") {
            return false;
        }
        opaque_value(value.as_str().trim_end_matches('.'))
    })
}

/// Letters and digits, and no path. One with a dot in it is a host, a file or
/// a field, unless it ends in a long run of mixed letters and digits.
fn opaque_value(value: &str) -> bool {
    let end = value.rsplit('.').next().unwrap_or(value);
    let has = |test: fn(&char) -> bool| end.chars().any(|c| test(&c));
    let dotted = value.contains('.');
    has(char::is_ascii_digit)
        && has(char::is_ascii_alphabetic)
        && !value.starts_with(['/', '~'])
        && (!dotted || end.len() >= 20)
        && ((has(char::is_ascii_uppercase) && has(char::is_ascii_lowercase))
            || !value.contains(['.', '/']))
}

/// "The password for the lab is X", "LAB_PASSWORD=X".
fn given_in_words(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let mut previous = b' ';
    for (at, byte) in lower.bytes().enumerate() {
        let inside = previous.is_ascii_alphanumeric();
        previous = byte;
        if inside || !matches!(byte, b'a' | b'p' | b's' | b't') {
            continue;
        }
        let Some(name) = NAME.find(&lower[at..]) else {
            continue;
        };
        let mut ends = vec![at + name.end()];
        // "secret" alone, and "secret key": either can be the name. So can
        // "secret" in front of "key", which `NAME` finds first.
        if name.as_str() == "secret" {
            let key = lower[ends[0]..].trim_start_matches([' ', '_', '-']);
            if key.starts_with("key") && lower.len() - key.len() <= ends[0] + 1 {
                ends.push(lower.len() - key.len() + 3);
            }
        }
        if ends.into_iter().any(|end| value_after(text, &lower, end)) {
            return true;
        }
    }
    false
}

/// Whether the name that ends at `end` is given a value.
fn value_after(text: &str, lower: &str, end: usize) -> bool {
    if let Some(sign) = SIGN.find(&text[end..])
        && is_value(
            text[end + sign.end()..]
                .split_whitespace()
                .next()
                .unwrap_or(""),
        )
    {
        return true;
    }
    if !lower[end..].starts_with(char::is_whitespace) {
        return false;
    }
    // for a b c d is set to X
    let words: Vec<&str> = lower[end..].split_whitespace().take(9).collect();
    let said: Vec<&str> = text[end..].split_whitespace().take(9).collect();
    let mut verbs = vec![0];
    if matches!(words.first(), Some(&("for" | "of" | "on" | "to"))) {
        for count in 1..=4 {
            match words.get(count) {
                None | Some(&("which" | "that" | "whose" | "where" | "and" | "but")) => break,
                Some(_) => verbs.push(count + 1),
            }
        }
    }
    verbs.into_iter().any(|verb| {
        if !matches!(words.get(verb), Some(&("is" | "was" | "is:" | "was:"))) {
            return false;
        }
        let next = match (words.get(verb + 1), words.get(verb + 2)) {
            (Some(&("now" | "now:")), _) => verb + 2,
            (Some(&"set"), Some(&("to" | "to:"))) => verb + 3,
            _ => verb + 1,
        };
        said.get(next).is_some_and(|value| is_value(value))
    })
}

fn is_value(word: &str) -> bool {
    let value = word.trim_start_matches(['"', '\'', '“', '‘', '*', '`']);
    value.chars().nth(5).is_some()
        && GIVEN.is_match(value)
        && !NO_VALUE.is_match(value)
        && !VARIABLE.is_match(value)
}

/// A long run is opaque when its pieces (between `/`, `-` and `_`) that mix
/// letters and digits add up, or when it mixes cases and digits and some piece
/// is not made of words. Paths and names with dashes are neither.
fn opaque_run(run: &str) -> bool {
    let pieces = || run.split(['/', '_', '-']);
    let mixed: usize = pieces()
        .filter(|piece| {
            piece.len() >= 6
                && piece.bytes().any(|b| b.is_ascii_digit())
                && piece.bytes().any(|b| b.is_ascii_alphabetic())
        })
        .map(str::len)
        .sum();
    if mixed >= 20 {
        return true;
    }
    let has = |test: fn(&u8) -> bool| run.bytes().any(|b| test(&b));
    if has(u8::is_ascii_uppercase)
        && has(u8::is_ascii_lowercase)
        && has(u8::is_ascii_digit)
        && !pieces().all(|piece| WORDY.is_match(piece))
    {
        return true;
    }
    // Hex that is split into short groups (8f3a-91bc-04de-…).
    let joined: String = pieces().collect();
    joined.len() >= 32
        && joined.bytes().all(|b| b.is_ascii_hexdigit())
        && joined.bytes().any(|b| b.is_ascii_digit())
        && joined.bytes().any(|b| b.is_ascii_alphabetic())
}

#[cfg(test)]
#[path = "secrets_tests.rs"]
mod tests;
