//! Finds secrets anywhere in a text, by what stands around them (a key, an
//! option, a `name` beside its `value`, a URL's sign-in) or by their own form.

use std::ops::Range;
use std::sync::LazyLock;

use labby_runtime::redact::is_sensitive_key;
use regex::Regex;

use super::{MASK, is_secret_key};

/// Longest name of a variable or header that is looked at.
const MAX_NAME: usize = 128;

/// A secret by its own form. Group 1 is the secret; what stands before it is
/// a word boundary, an escape or a terminal colour.
static SHAPE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?x)(?:\b|_|\\[nrt]|%[0-9A-Fa-f]{2}|\x1b\[[0-9;]*m)(
            sk-(?:ant|proj|or|svcacct|admin)-[A-Za-z0-9_-]{4,}
            |sk-[A-Za-z0-9]{20,}
            |[srp]k_(?:live|test)_[A-Za-z0-9]{6,}
            |gh[opusr]_[A-Za-z0-9]{6,}
            |github_pat_[A-Za-z0-9_]{6,}
            |gl(?:pat|ptt|dt|rt|cbt|soat|deploy)-[A-Za-z0-9_.-]{6,}
            |A(?:KI|SI)A[A-Z0-9]{12,}
            |AIza[A-Za-z0-9_-]{20,}
            |ya29\.[A-Za-z0-9_-]{8,}
            |xox[a-z]-[A-Za-z0-9-]{6,}
            |xapp-[A-Za-z0-9-]{10,}
            |npm_[A-Za-z0-9]{20,}
            |hf_[A-Za-z0-9]{16,}
            |tskey-[A-Za-z0-9-]{6,}
            |eyJ[A-Za-z0-9_-]{8,}(?:\.[A-Za-z0-9_-]*){0,4}
        )",
    )
});

/// A private key in PEM form, to its end or the end of the text.
static PRIVATE_KEY: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"(?s)(-----BEGIN[A-Z ]*PRIVATE KEY-----.*?(?:-----END[A-Z ]*PRIVATE KEY-----|\z))")
});

/// The sign-in of a URL: `user:password`, one long word, or any one word of a
/// web address (`ssh://git@host` names a user). A password with a bare `/` in
/// it ends at the first `@`; `host:3000/…@…` is a port and a path.
static URL_SIGN_IN: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r#"(?x)
        ://([^\s/?\#:@"'`<>]{16,}|[^\s/?\#:@"'`<>]*:[^\s/"'`<>]*)@
        |(?i:https?)://([^\s/?\#:@"'`<>]+)@
        |://([^\s/?\#:@"'`<>\[]*:(?:[0-9]*[^\s/?\#@"'`<>0-9][^\s/@"'`<>]*/[^\s@"'`<>]*))@"#,
    )
});

/// A key and what parts it from its value: dashes, name, closing quote, then
/// a sign, a comma (an argument list) or a space (a command line).
static KEY: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r#"(?x)
        (?P<dashes>-{0,2})(?P<key>[A-Za-z0-9_][A-Za-z0-9_.-]*)(?P<quote>\\*["'`]?)
        (?:(?:\s|\x1b\[[0-9;]*m)*(?:(?P<sign>=>|:=|==?|:)|(?P<comma>,))|(?P<gap>\s+))"#,
    )
});

/// Spaces and terminal colours before a value.
static GAP: LazyLock<Regex> = LazyLock::new(|| pattern(r"^(?:\s|\x1b\[[0-9;]*m)*"));

#[expect(clippy::expect_used, reason = "the patterns are constants")]
fn pattern(text: &str) -> Regex {
    Regex::new(text).expect("a constant pattern is valid")
}

/// The text with every secret that is found in it masked. The work grows with
/// the length of the text and no faster.
pub(super) fn mask(text: &str) -> String {
    let mut found = keyed(text);
    for shape in [&*SHAPE, &*PRIVATE_KEY, &*URL_SIGN_IN] {
        let secrets = shape.captures_iter(text);
        let secrets = secrets.filter_map(|it| it.iter().skip(1).flatten().next());
        found.extend(secrets.map(|it| it.range()));
    }
    found.sort_by_key(|range| range.start);
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    for range in found {
        if range.start >= done {
            out.push_str(&text[done..range.start]);
            out.push_str(MASK);
        }
        done = done.max(range.end);
    }
    out.push_str(&text[done..]);
    out
}

/// The text holds a word with the form of a known token.
pub(super) fn holds_token(text: &str) -> bool {
    SHAPE.is_match(text)
}

/// The text starts a private key and does not end it: the lines after it are
/// its body.
pub(super) fn leaves_key_open(text: &str) -> bool {
    text.rfind("PRIVATE KEY-----").is_some_and(|at| {
        let start = text[..at].rfind("-----BEGIN");
        start.is_some() && start > text[..at].rfind("-----END")
    })
}

/// The part of a private key that a line after its first one holds: the whole
/// line, or a long last word behind a log's prefix. Empty for the headers of
/// an encrypted key, `None` where the line is no part of a key.
pub(super) fn key_body(line: &str) -> Option<Range<usize>> {
    /// Shortest usual line of a key.
    const LINE: usize = 40;
    let line = line.trim_end();
    let start = line.trim_start();
    if start.starts_with("Proc-Type:") || start.starts_with("DEK-Info:") {
        return Some(0..0);
    }
    let word = line.rsplit(char::is_whitespace).next().unwrap_or_default();
    let base64 = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=');
    let body = word.bytes().all(base64) && (word == start || word.len() >= LINE);
    body.then(|| line.len() - word.len()..line.len())
}

/// An option such as `--api-key` whose value is the next argument.
pub(super) fn is_secret_option(argument: &str) -> bool {
    argument.starts_with('-') && names_option(argument.trim_start_matches('-'))
}

/// The values that a key, an option or a `name` beside them calls secret.
fn keyed(text: &str) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut at = 0;
    // Of a `name` and `value` pair: whether the name is one of a secret, and
    // where a value that came before its name starts.
    let (mut named, mut unnamed) = (None, None);
    while let Some(it) = KEY.captures_at(text, at) {
        let (Some(whole), Some(key)) = (it.get(0), it.name("key")) else {
            break;
        };
        at = whole.end();
        let option = it.name("dashes").is_some_and(|dashes| !dashes.is_empty());
        let start = at + GAP.find(&text[at..]).map_or(0, |gap| gap.end());
        let key_name = key.as_str().rsplit('.').next().unwrap_or_default();
        if it.name("sign").is_none() {
            // `--token` in a sentence is no more than its name.
            let quoted = it.name("quote").is_some_and(|quote| !quote.is_empty());
            let next_line = it
                .name("gap")
                .is_some_and(|gap| gap.as_str().contains('\n'));
            let list = it.name("comma").is_some() || !quoted || opens_quote(&text[start..]);
            if option && list && !next_line && names_option(key_name) {
                let from = opening(text, start).from;
                if !text[from..].starts_with(MASK) && !is_prose(&text[from..]) {
                    let value = value(text, start, false);
                    at = value.end.max(at);
                    found.push(value);
                }
            }
            continue;
        }
        // `module::item` and `scheme://host` are no keys.
        if text[start..].starts_with("//") || text[at..].starts_with(':') {
            continue;
        }
        let lower = key_name.to_ascii_lowercase();
        if matches!(lower.as_str(), "name" | "key") {
            // No further than a name is long, so that no text is read twice.
            let limit = text.floor_char_boundary(start + MAX_NAME);
            let name = value(&text[..limit], start, false);
            named = is_secret_key(&text[name.clone()]).then_some(name.end);
            if named.is_some()
                && let Some(from) = unnamed.take()
            {
                let before = value(&text[..key.start()], from, false);
                if !text[before.end..key.start()].contains('}') {
                    found.push(before);
                }
            }
        }
        let query = text[..key.start()].ends_with(['?', '&', '#']);
        let paired = lower == "value"
            && named
                .take()
                .is_some_and(|from| from <= key.start() && !text[from..key.start()].contains('}'));
        if paired
            || names_secret(key_name)
            || option && names_option(key_name)
            || query && names_query(&lower)
        {
            let open = opening(text, start);
            let rest = &text[open.from..];
            if !rest.starts_with(MASK) && !is_path(rest) {
                let value = if lower.ends_with("cookie") && open.quote.is_none() {
                    start..until(text, start, &['\n', '"', '\'', '`'])
                } else {
                    value(text, start, query)
                };
                at = value.end.max(at);
                found.push(value);
            }
        } else if lower == "value" {
            unnamed = Some(start);
        }
    }
    found.retain(|range| !range.is_empty());
    found
}

/// Where a value starts, and the quote it is in.
struct Opening {
    from: usize,
    quote: Option<char>,
    escapes: usize,
}

fn opening(text: &str, start: usize) -> Opening {
    // Rust's debug form of an optional value.
    let start = match text[start..].strip_prefix("Some(") {
        Some(rest) => text.len() - rest.len(),
        None => start,
    };
    let rest = &text[start..];
    let escapes = rest.len() - rest.trim_start_matches('\\').len();
    let quote = rest[escapes..].chars().next();
    match quote.filter(|it| matches!(it, '"' | '\'' | '`')) {
        Some(quote) => Opening {
            from: start + escapes + 1,
            quote: Some(quote),
            escapes,
        },
        None => Opening {
            from: start,
            quote: None,
            escapes: 0,
        },
    }
}

/// The value that starts at `start`, without its quotes.
fn value(text: &str, start: usize, query: bool) -> Range<usize> {
    let open = opening(text, start);
    let start = open.from;
    if let Some(quote) = open.quote {
        return start..closing(text, start, quote, open.escapes);
    }
    let rest = &text[start..];
    if rest.starts_with('[') && !rest.starts_with(MASK) {
        return start..rest.find(']').map_or(text.len(), |end| start + end + 1);
    }
    let end = bare_end(text, start, query);
    let scheme = ["bearer", "basic", "token", "digest"]
        .iter()
        .any(|it| it.eq_ignore_ascii_case(&text[start..end]));
    let next = end + GAP.find(&text[end..]).map_or(0, |gap| gap.end());
    if scheme && next > end {
        return start..bare_end(text, next, query);
    }
    start..end
}

fn bare_end(text: &str, start: usize, query: bool) -> usize {
    let word = text[start..]
        .find(|c: char| {
            c.is_whitespace()
                || matches!(c, '"' | '\'' | '`' | '\x1b')
                || query && matches!(c, '&' | '#')
        })
        .map_or(&text[start..], |end| &text[start..start + end]);
    start
        + word
            .trim_end_matches([',', ';', '.', ':', ')', ']', '}', '>', '\\'])
            .len()
}

fn until(text: &str, start: usize, ends: &[char]) -> usize {
    text[start..]
        .find(ends)
        .map_or(text.len(), |end| start + end)
}

/// Where a quoted value ends. Inside a quoted text its quotes carry
/// `escapes` backslashes, and quotes of its own carry more.
fn closing(text: &str, from: usize, quote: char, escapes: usize) -> usize {
    let mut run = 0;
    for (at, c) in text[from..].char_indices() {
        if c == '\\' {
            run += 1;
            continue;
        }
        if c == quote {
            if escapes == 0 && run % 2 == 0 {
                return from + at;
            }
            if escapes > 0 && run <= escapes {
                return from + at - run;
            }
        }
        run = 0;
    }
    text.len()
}

fn opens_quote(rest: &str) -> bool {
    rest.trim_start_matches('\\').starts_with(['"', '\'', '`'])
}

/// `accessToken`, `X-Api-Key` and `GITHUB_TOKEN` in one form.
fn snake(key: &str) -> String {
    let mut out = String::with_capacity(key.len() + 4);
    let mut small = false;
    for c in key.chars() {
        if c.is_ascii_uppercase() && small {
            out.push('_');
        }
        small = c.is_ascii_lowercase() || c.is_ascii_digit();
        out.push(if c == '-' {
            '_'
        } else {
            c.to_ascii_lowercase()
        });
    }
    out
}

/// A key that names a secret, and not a count of tokens or a path to a key.
pub(super) fn names_secret(key: &str) -> bool {
    if key.len() > MAX_NAME {
        return false;
    }
    let key = snake(key);
    is_sensitive_key(&key)
        || matches!(key.as_str(), "key" | "auth" | "credentials")
        || [
            "password",
            "passwd",
            "passphrase",
            "apikey",
            "cookie",
            "_pat",
        ]
        .iter()
        .any(|end| key.ends_with(end))
}

fn names_option(key: &str) -> bool {
    names_secret(key) || matches!(key, "pass" | "pwd" | "pat")
}

fn names_query(key: &str) -> bool {
    matches!(key, "code" | "sig" | "signature" | "x-amz-signature")
}

/// What follows an option's name in a sentence or usage text, or the next
/// option.
fn is_prose(rest: &str) -> bool {
    const WORDS: &str = "a an and argument as can cannot does expects flag for from has if in \
                         instead is must needs not on option or parameter required requires \
                         should the to value was when with";
    if rest.starts_with("--") || rest.starts_with('<') {
        return true;
    }
    // No more than the longest of them and what ends it.
    let word = &rest[..rest.floor_char_boundary(12)];
    let ends = |c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | ',' | ';' | ':');
    let word = word.split(ends).next().unwrap_or_default();
    let word = word.trim_end_matches('.');
    word.starts_with('-') && word.len() == 2 || WORDS.split(' ').any(|it| it == word)
}

/// A path to a file with a secret in it, which is no secret.
fn is_path(value: &str) -> bool {
    const ROOTS: &[&str] = &[
        "./", "../", "~/", "/etc/", "/home/", "/mnt/", "/opt/", "/root/", "/run/", "/tmp/",
        "/usr/", "/var/", "/Users/",
    ];
    ROOTS.iter().any(|root| value.starts_with(root))
}
