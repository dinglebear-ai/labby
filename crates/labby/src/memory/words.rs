//! What a text names: its words, paths, hosts, issues and subject.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

static WORD: LazyLock<Regex> = LazyLock::new(|| {
    #[expect(clippy::expect_used, reason = "the pattern is a constant")]
    Regex::new(r"[\p{L}\p{N}_]+").expect("the pattern is valid")
});

/// Words that say nothing about what a message is about.
const COMMON: &[&str] = &[
    "a", "an", "the", "to", "for", "of", "in", "on", "is", "are", "it", "my", "me", "you", "what",
    "which", "who", "how", "where", "when", "why", "please", "today", "labby", "chat", "chats",
];

/// Words that hold a sentence together. A search still looks for them, but two
/// texts that share only these have nothing in common.
const FILLER: &[&str] = &[
    "about", "after", "all", "also", "am", "and", "any", "as", "at", "be", "been", "before", "but",
    "by", "can", "could", "did", "do", "does", "from", "get", "had", "has", "have", "he", "her",
    "here", "his", "i", "if", "into", "its", "just", "let", "like", "may", "no", "not", "now",
    "or", "our", "out", "she", "should", "so", "some", "than", "that", "their", "them", "then",
    "there", "these", "they", "this", "those", "up", "us", "was", "we", "were", "will", "with",
    "would", "your",
];
/// Names of standards and the like, which look like the key of an issue.
const NO_PROJECT: &[&str] = &["gpt", "http", "iso", "rfc", "sha", "utf"];

/// Each different word of `text`, in lower case and in order.
pub(crate) fn terms(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    let mut seen = HashSet::new();
    WORD.find_iter(&lower)
        .map(|word| word.as_str())
        .filter(|word| seen.insert(*word))
        .map(ToOwned::to_owned)
        .collect()
}

pub(crate) fn is_common(word: &str) -> bool {
    COMMON.contains(&word)
}

pub(crate) fn is_filler(word: &str) -> bool {
    // A letter alone is left over from "e.g." or "it's".
    FILLER.contains(&word) || matches!(word.as_bytes(), [letter] if letter.is_ascii_alphabetic())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Path,
    Host,
    Issue,
}

/// A name that means one thing exactly, such as `/srv/backups`, `lab.example`
/// or `EX-17`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Identifier {
    pub(crate) kind: Kind,
    pub(crate) name: String,
}

pub(crate) fn identifiers(text: &str) -> Vec<Identifier> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | '-')))
        .filter_map(identifier)
        .collect()
}

fn identifier(run: &str) -> Option<Identifier> {
    let run = run.trim_end_matches(['.', '/']);
    if run.contains('/') {
        let inside = run.strip_prefix('/').unwrap_or(run);
        // "and/or" and "read/write" are words, and "24/7" is a saying.
        let plain = |piece: &str| {
            piece.bytes().all(|b| b.is_ascii_alphabetic())
                || piece.bytes().all(|b| b.is_ascii_digit())
        };
        if inside == run && run.matches('/').count() == 1 && run.split('/').all(plain) {
            return None;
        }
        return (inside.contains('/') && inside.split('/').all(|piece| !piece.is_empty())).then(
            || Identifier {
                kind: Kind::Path,
                name: run.to_owned(),
            },
        );
    }
    if run.contains('.') {
        // "e.g" is short for something, and "22.4" is a number or a version.
        let letters = run.split('.').all(|piece| piece.len() == 1);
        let run_of_numbers = run.trim_start_matches(['v', 'V']);
        let number = run_of_numbers
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'.');
        if (letters && !number) || (number && run.split('.').count() != 4) {
            return None;
        }
        return run
            .split('.')
            .all(|piece| !piece.is_empty())
            .then(|| Identifier {
                kind: Kind::Host,
                name: run.to_lowercase(),
            });
    }
    let (project, number) = run.split_once('-')?;
    (project.starts_with(|c: char| c.is_ascii_alphabetic())
        && project.bytes().all(|b| b.is_ascii_alphanumeric())
        && !number.is_empty()
        && number.bytes().all(|b| b.is_ascii_digit())
        && !NO_PROJECT.contains(&project.to_lowercase().as_str()))
    .then(|| Identifier {
        kind: Kind::Issue,
        name: run.to_lowercase(),
    })
}

/// What a fact is about when it says so: `atlas` in "For project Atlas, …".
pub(crate) fn subject(text: &str) -> String {
    fn after<'a>(text: &'a str, start: &str) -> Option<&'a str> {
        text.get(..start.len())?
            .eq_ignore_ascii_case(start)
            .then(|| &text[start.len()..])
    }
    let Some(rest) = after(text, "for ") else {
        return String::new();
    };
    let rest = after(rest, "project ").unwrap_or(rest);
    rest.split_once(',')
        .map(|(name, _)| terms(name).join(" "))
        .unwrap_or_default()
}

#[cfg(test)]
#[path = "words_tests.rs"]
mod tests;
