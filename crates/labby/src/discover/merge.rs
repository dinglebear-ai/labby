//! Show each thing once, and the likeliest first.
//!
//! Two servers are the same when they have an address or a package in common, two
//! skills when one owner has both under one name, and two plugins when one maker
//! has both under one name.

use std::cmp::Reverse;
use std::collections::HashMap;

use super::{Item, Kind, Place, plain};

/// Merge the same things. The first of them gives the id and the texts, so the
/// source that tells most of a thing comes first.
pub(crate) fn merge(items: impl IntoIterator<Item = Item>) -> Vec<Item> {
    let mut merged: Vec<Item> = Vec::new();
    let mut by_key: HashMap<(Kind, String), usize> = HashMap::new();
    for item in items {
        let key = |key: &String| (item.kind, key.clone());
        let known = item.keys.iter().find_map(|k| by_key.get(&key(k)).copied());
        let at = known.unwrap_or(merged.len());
        for k in &item.keys {
            by_key.entry(key(k)).or_insert(at);
        }
        match known {
            Some(at) => join(&mut merged[at], item),
            None => merged.push(item),
        }
    }
    merged
}

fn join(into: &mut Item, item: Item) {
    for place in item.found_in {
        let known = |known: &Place| known.source == place.source;
        if !into.found_in.iter().any(known) {
            into.found_in.push(place);
        }
    }
    // The public marketplaces are curated, so what they have is the real one.
    into.official |= item.official;
    into.installs = into.installs.max(item.installs);
    for (own, other) in [
        (&mut into.by, item.by),
        (&mut into.description, item.description),
        (&mut into.version, item.version),
        (&mut into.link, item.link),
    ] {
        if own.is_none() {
            *own = other;
        }
    }
    into.parts = into.parts.take().or(item.parts);
    into.added = into.added.take().or(item.added);
    into.keys.extend(item.keys);
}

/// The words someone looks for.
pub(crate) struct Query(Vec<String>);

impl Query {
    pub(crate) fn new(text: &str) -> Self {
        let words = text.split(|c: char| !c.is_alphanumeric());
        Self(
            words
                .filter(|word| !word.is_empty())
                .map(str::to_lowercase)
                .collect(),
        )
    }

    /// How well `item` fits; `None` when a word is nowhere in it. A plural fits
    /// the word without its `s`.
    pub(crate) fn score(&self, item: &Item) -> Option<u64> {
        let title = item.title.to_lowercase();
        let name = item.name.to_lowercase();
        let by = item.by.as_deref().unwrap_or_default().to_lowercase();
        let text = item.description.as_deref().unwrap_or_default();
        let text = text.to_lowercase();
        let whole: String = self.0.concat();
        let mut score = 0;
        for word in &self.0 {
            let stem = word.strip_suffix('s').filter(|stem| stem.len() > 2);
            let stem = stem.unwrap_or(word);
            let is_word = |text: &str| {
                text.split(|c: char| !c.is_alphanumeric())
                    .any(|found| found == word || found == stem)
            };
            score += if is_word(&title) {
                60
            } else if title.contains(stem) || is_word(&name) {
                40
            } else if name.contains(stem) || by.contains(stem) {
                25
            } else if is_word(&text) {
                12
            } else if text.contains(stem) {
                6
            } else {
                return None;
            };
        }
        if plain(&title) == whole {
            // Anyone can name a skill after what people look for.
            score += if item.kind == Kind::Skill { 20 } else { 60 };
        }
        if plain(&by).starts_with(&whole) {
            score += 30;
        }
        Some(score + worth(item))
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// What speaks for an item whatever was looked for.
fn worth(item: &Item) -> u64 {
    let installs = item.installs.unwrap_or_default().max(1);
    // About 12 for every digit; `ilog2` is exact where a float would not be.
    let known = u64::from(installs.ilog2()) * 36 / 10;
    let places = 10 * (item.found_in.len() as u64 - 1);
    known + places + if item.official { 45 } else { 0 }
}

/// Keep what fits `query`, best first. Without words everything fits.
pub(crate) fn rank(items: Vec<Item>, query: &Query) -> Vec<Item> {
    let mut scored: Vec<(u64, Item)> = items
        .into_iter()
        .filter_map(|item| Some((query.score(&item)?, item)))
        .collect();
    scored.sort_by_cached_key(|(score, item)| {
        (
            Reverse(*score),
            Reverse(item.installs),
            item.title.to_lowercase(),
        )
    });
    scored.into_iter().map(|(_, item)| item).collect()
}
