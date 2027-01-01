//! Turns text into the numbers that the model reads: BERT's WordPiece, without
//! capitals and accents.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;
use serde::Deserialize;
use unicode_normalization::UnicodeNormalization as _;

const UNKNOWN: i32 = 100;
const FIRST: i32 = 101;
const LAST: i32 = 102;
/// What the model was trained on, with its first and last token.
const MAX_TOKENS: usize = 256;
const MAX_WORD: usize = 100;

fn class(text: &str) -> Regex {
    #[expect(clippy::expect_used, reason = "the patterns are constants")]
    Regex::new(text).expect("the pattern is valid")
}
static PUNCTUATION: LazyLock<Regex> = LazyLock::new(|| class(r"^\p{P}$"));
static MARK: LazyLock<Regex> = LazyLock::new(|| class(r"^\p{Mn}$"));
static CONTROL: LazyLock<Regex> = LazyLock::new(|| class(r"^\p{C}$"));

fn is(class: &Regex, c: char) -> bool {
    class.is_match(c.encode_utf8(&mut [0; 4]))
}

pub(crate) struct Tokenizer {
    words: HashMap<String, i32>,
}

impl Tokenizer {
    /// Read the vocabulary out of a `tokenizer.json`.
    pub(crate) fn read(json: &[u8]) -> Result<Self, String> {
        #[derive(Deserialize)]
        struct File {
            model: Model,
        }
        #[derive(Deserialize)]
        struct Model {
            vocab: HashMap<String, i32>,
        }
        let file: File = serde_json::from_slice(json)
            .map_err(|_| "its vocabulary could not be read".to_owned())?;
        Ok(Self {
            words: file.model.vocab,
        })
    }

    pub(crate) fn encode(&self, text: &str) -> Vec<i32> {
        let mut ids = vec![FIRST];
        for word in split(text) {
            self.pieces(&word, &mut ids);
            if ids.len() >= MAX_TOKENS {
                break;
            }
        }
        ids.truncate(MAX_TOKENS - 1);
        ids.push(LAST);
        ids
    }

    /// The longest pieces of `word` that the model knows, from its start.
    fn pieces(&self, word: &str, ids: &mut Vec<i32>) {
        let ends: Vec<usize> = word
            .char_indices()
            .map(|(at, c)| at + c.len_utf8())
            .collect();
        let known = ids.len();
        let (mut start, mut from) = (0, 0);
        while ends.len() <= MAX_WORD && from < ends.len() {
            let found = (from..ends.len()).rev().find_map(|to| {
                let piece = &word[start..ends[to]];
                let id = if start == 0 {
                    self.words.get(piece)
                } else {
                    self.words.get(&format!("##{piece}"))
                };
                id.map(|id| (*id, to))
            });
            let Some((id, to)) = found else { break };
            ids.push(id);
            start = ends[to];
            from = to + 1;
        }
        if from < ends.len() {
            ids.truncate(known);
            ids.push(UNKNOWN);
        }
    }
}

/// The words and signs of `text`, as the model wants them.
fn split(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut end = |word: &mut String| {
        if !word.is_empty() {
            words.push(std::mem::take(word));
        }
    };
    for c in text.nfd() {
        // Line breaks and tabs are controls and spaces; they part words.
        if c.is_whitespace() {
            end(&mut word);
        } else if c == '\u{fffd}' || is(&CONTROL, c) || is(&MARK, c) {
        } else if c.is_ascii_punctuation() || is(&PUNCTUATION, c) || is_ideograph(c) {
            end(&mut word);
            word.extend(c.to_lowercase());
            end(&mut word);
        } else {
            word.extend(c.to_lowercase());
        }
    }
    end(&mut word);
    words
}

/// Chinese characters stand alone: they are written without spaces.
fn is_ideograph(c: char) -> bool {
    matches!(u32::from(c),
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x2_0000..=0x2_A6DF | 0x2_A700..=0x2_B73F
        | 0x2_B740..=0x2_B81F | 0x2_B920..=0x2_CEAF | 0xF900..=0xFAFF | 0x2_F800..=0x2_FA1F)
}

#[cfg(test)]
#[path = "tokens_tests.rs"]
mod tests;
