//! Writes a changed gateway configuration into the operator's `config.toml`.
//!
//! Only values that differ from what the file already means are edited. The
//! file header, comments, formatting, settings left at their default and keys
//! this version does not know stay as the operator wrote them.

use std::collections::BTreeMap;

use serde::Serialize;
use toml_edit::visit_mut::VisitMut;
use toml_edit::{DocumentMut, Item, Table, TableLike};

/// Render `candidate`'s `owned_keys` into `raw`.
///
/// `parse` turns TOML text into the typed configuration exactly as a reload
/// does; the result is parsed back through it before it is returned. `explicit`
/// names owned keys that are written even when the file relies on their default.
pub fn render_owned_config<T: Serialize>(
    raw: &str,
    candidate: &T,
    owned_keys: &[&str],
    explicit: &[&str],
    parse: impl Fn(&str) -> anyhow::Result<T>,
) -> anyhow::Result<String> {
    let owned = |config: &T| -> anyhow::Result<toml::Table> {
        let mut table = toml::Table::try_from(config)?;
        table.retain(|key, _| owned_keys.iter().any(|owned| key == *owned));
        Ok(table)
    };
    let rendered_whole = toml::to_string(candidate)?;
    let mut source: DocumentMut = rendered_whole.parse()?;
    let windows_lines = raw.contains("\r\n") && !raw.replace("\r\n", "").contains('\n');
    if windows_lines {
        EscapeNewlines.visit_document_mut(&mut source);
    }
    let current = owned(&parse(raw)?)?;
    let desired = owned(candidate)?;
    // What a reload makes of the candidate, which is what the file must mean.
    let intended = owned(&parse(&rendered_whole)?)?;
    let means_intended = |text: &str| {
        parse(text)
            .and_then(|config| owned(&config))
            .is_ok_and(|config| config == intended)
    };

    let (header, body) = split_file_header(raw);
    let original: DocumentMut = body.parse()?;
    let written = |key: &&str| original.contains_key(key) || source.get(key).is_none();
    if current == desired && explicit.iter().all(written) {
        return Ok(raw.to_string());
    }
    let finish = |mut document: DocumentMut| {
        for key in explicit {
            if !document.contains_key(key)
                && let Some(item) = source.get(key)
            {
                document.insert(key, detached(item));
            }
        }
        settle_comments(&original, &mut document);
        let body = document.to_string();
        // A header that ends the file may lack its final newline.
        let separator = if header.is_empty() || header.ends_with('\n') || body.is_empty() {
            ""
        } else {
            "\n"
        };
        let text = format!("{header}{separator}{body}");
        if windows_lines {
            text.replace("\r\n", "\n").replace('\n', "\r\n")
        } else {
            text
        }
    };

    let mut edited = original.clone();
    merge_table(edited.as_table_mut(), &current, &desired, source.as_table());
    let edited = finish(edited);
    if means_intended(&edited) {
        return Ok(edited);
    }

    // The file spells a changed section in a way that cannot be edited in
    // place, such as reordered entries. Replace the changed sections whole.
    let mut replaced = original.clone();
    for key in owned_keys {
        if current.get(*key) != desired.get(*key) {
            replaced.remove(key);
            if let Some(item) = source.get(key) {
                replaced.insert(key, detached(item));
            }
        }
    }
    let replaced = finish(replaced);
    anyhow::ensure!(
        means_intended(&replaced),
        "the edited configuration would not read back as intended"
    );
    Ok(replaced)
}

/// CRLF conversion must not turn a newline in a new string into two bytes.
/// JSON string escapes also work in basic TOML strings. Only rewrite the
/// generated source, leaving operator formatting in the original untouched.
struct EscapeNewlines;

impl VisitMut for EscapeNewlines {
    fn visit_string_mut(&mut self, node: &mut toml_edit::Formatted<String>) {
        if node.value().contains('\n')
            && let Ok(quoted) = serde_json::to_string(node.value())
            && let Ok(toml_edit::Value::String(escaped)) = quoted.parse()
        {
            *node = escaped;
        }
    }
}

/// Keep the comments between tables with the entry they describe.
///
/// `toml_edit` stores all text between two tables on the later one. Comments
/// that touch the lines above them belong to the earlier table, so they leave
/// with it and stay above a table added after it. Comments standing alone
/// between blank lines belong to neither and always stay.
fn settle_comments(original: &DocumentMut, document: &mut DocumentMut) {
    let mut gaps = Vec::new();
    visit_tables(original.clone().as_table_mut(), &mut 0, &mut |at, table| {
        gaps.push((Some(at), text_above(table)));
    });
    gaps.sort_by_key(|(at, _)| *at);
    let trailing = original.trailing().as_str().unwrap_or_default();
    gaps.push((None, trailing.to_string()));

    // Tables that stayed, and the first new table written after each position.
    let mut stayed = BTreeMap::new();
    let mut added = BTreeMap::new();
    visit_tables(document.as_table_mut(), &mut 0, &mut |at, table| {
        if table.position().is_some() {
            stayed.insert(at, None);
        } else {
            added.entry(at).or_insert(None);
        }
    });

    let mut previous = 0;
    let mut carried: Option<String> = None;
    for (at, gap) in gaps {
        let (above, alone, below) = split_gap(&gap, at.is_none());
        let mut settled = false;
        let kept = if let Some(carried) = carried.take() {
            settled = true;
            join_gaps(carried, alone)
        } else if let Some(slot) = added.get_mut(&previous)
            && !above.is_empty()
        {
            settled = true;
            *slot = Some(format!("{}\n\n", above.trim_end()));
            alone.to_string()
        } else {
            format!("{above}{alone}")
        };
        let Some(at) = at else {
            if settled {
                let text = kept.trim_end();
                let newline = if text.is_empty() { "" } else { "\n" };
                document.set_trailing(format!("{text}{newline}"));
            }
            break;
        };
        if let Some(slot) = stayed.get_mut(&at) {
            if settled {
                *slot = Some(kept + below);
            }
            previous = at;
        } else {
            carried = Some(kept);
        }
    }

    visit_tables(document.as_table_mut(), &mut 0, &mut |at, table| {
        let slots = if table.position().is_some() {
            &mut stayed
        } else {
            &mut added
        };
        if let Some(text) = slots.remove(&at).flatten() {
            table.decor_mut().set_prefix(text);
        }
    });
}

/// Visit every table that has a header of its own, with the position it is
/// written at: its own, or for a new table that of the table before it.
fn visit_tables(table: &mut Table, last: &mut isize, visit: &mut dyn FnMut(isize, &mut Table)) {
    for (_, item) in table.iter_mut() {
        let children: Vec<&mut Table> = match item {
            Item::Table(child) => vec![child],
            Item::ArrayOfTables(children) => children.iter_mut().collect(),
            _ => continue,
        };
        for child in children {
            *last = child.position().unwrap_or(*last);
            let hidden =
                child.is_dotted() || (child.is_implicit() && child.get_values().is_empty());
            if !hidden {
                visit(*last, child);
            }
            visit_tables(child, last, visit);
        }
    }
}

fn text_above(table: &Table) -> String {
    let prefix = table.decor().prefix().and_then(|prefix| prefix.as_str());
    prefix.unwrap_or_default().to_string()
}

/// Split the text between two tables into the comments touching the earlier
/// one, those standing alone, and those touching the later one. Without a
/// blank line all of it touches the later table, or at the end of the file the
/// earlier one.
fn split_gap(gap: &str, at_end: bool) -> (&str, &str, &str) {
    let mut offset = 0;
    let mut blanks: Option<(usize, usize)> = None;
    for line in gap.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        if line.ends_with('\n') && line.trim().is_empty() {
            blanks = Some((blanks.map_or(start, |(first, _)| first), offset));
        }
    }
    let (first, last) = match (blanks, at_end) {
        (Some((first, _)), true) => (first, gap.len()),
        (Some(blanks), false) => blanks,
        (None, true) => (gap.len(), gap.len()),
        (None, false) => (0, 0),
    };
    (&gap[..first], &gap[first..last], &gap[last..])
}

/// Join two gaps without adding up their blank lines.
fn join_gaps(before: String, after: &str) -> String {
    if after.is_empty() || (after.trim().is_empty() && !before.trim().is_empty()) {
        before
    } else if before.trim().is_empty() {
        after.to_string()
    } else {
        before + after.trim_start_matches(['\r', '\n'])
    }
}

/// Split off the leading comment block, up to its last blank line. Comments
/// directly above the first setting describe that setting and stay with it.
fn split_file_header(raw: &str) -> (&str, &str) {
    let mut offset = 0;
    let mut header_end = 0;
    for line in raw.split_inclusive('\n') {
        let text = line.trim();
        if !text.is_empty() && !text.starts_with('#') {
            return raw.split_at(header_end);
        }
        offset += line.len();
        if text.is_empty() {
            header_end = offset;
        }
    }
    raw.split_at(offset)
}

fn merge_table(
    document: &mut dyn TableLike,
    current: &toml::Table,
    desired: &toml::Table,
    source: &dyn TableLike,
) {
    for key in current.keys() {
        if !desired.contains_key(key) {
            document.remove(key);
        }
    }
    for (key, item) in source.iter() {
        let Some(want) = desired.get(key) else {
            continue;
        };
        let have = current.get(key);
        if have == Some(want) {
            continue;
        }
        if let (Some(toml::Value::Table(have)), toml::Value::Table(want), Some(item)) =
            (have, want, item.as_table_like())
        {
            if !document.contains_key(key) {
                document.insert(key, Item::Table(Table::new()));
            }
            if let Some(child) = document.get_mut(key).and_then(Item::as_table_like_mut) {
                merge_table(child, have, want, item);
                continue;
            }
        }
        if let (Some(toml::Value::Array(have)), toml::Value::Array(want)) = (have, want)
            && merge_entries(document, key, have, want, item)
        {
            continue;
        }
        set_item(document, key, item);
    }
}

/// Edit an `[[array.of.tables]]` entry by entry. Returns false when the file
/// does not spell the array that way.
fn merge_entries(
    document: &mut dyn TableLike,
    key: &str,
    current: &[toml::Value],
    desired: &[toml::Value],
    source: &Item,
) -> bool {
    let Some(entries) = document
        .get_mut(key)
        .and_then(Item::as_array_of_tables_mut)
        .filter(|entries| entries.len() == current.len())
    else {
        return false;
    };
    if desired.is_empty() {
        document.remove(key);
        return true;
    }
    let Some(source) = source
        .as_array_of_tables()
        .filter(|source| source.len() == desired.len())
    else {
        return false;
    };

    // Pair identical entries first, so a repeated name finds its own entry,
    // then entries of the same name, then an entry renamed in place.
    let mut unused: Vec<bool> = vec![true; current.len()];
    let mut matches: Vec<Option<usize>> = vec![None; desired.len()];
    let same_name = |have: &toml::Value, want: &toml::Value| {
        have.get("name").is_some() && have.get("name") == want.get("name")
    };
    let pairings: [&dyn Fn(&toml::Value, &toml::Value) -> bool; 2] =
        [&|have, want| have == want, &same_name];
    for pairs in pairings {
        for (want, found) in desired.iter().zip(&mut matches) {
            if found.is_none() {
                *found =
                    (0..current.len()).find(|&index| unused[index] && pairs(&current[index], want));
                if let Some(index) = *found {
                    unused[index] = false;
                }
            }
        }
    }
    if current.len() == desired.len() {
        for (index, found) in matches.iter_mut().enumerate() {
            if found.is_none() && unused[index] && is_renamed(&current[index], &desired[index]) {
                *found = Some(index);
            }
        }
    }

    let mut tables = Vec::with_capacity(desired.len());
    for ((want, item), found) in desired.iter().zip(source.iter()).zip(matches) {
        let existing = found.and_then(|index| {
            Some((
                entries.get(index)?.clone(),
                current[index].as_table()?,
                want.as_table()?,
            ))
        });
        tables.push(match existing {
            Some((mut table, have, want)) => {
                merge_table(&mut table, have, want, item);
                table
            }
            None => detached_table(item),
        });
    }
    entries.clear();
    for table in tables {
        entries.push(table);
    }
    true
}

/// Whether `want` is `have` under a new name, rather than another entry that
/// took its place: nothing else changed, or it still reaches the same target.
fn is_renamed(have: &toml::Value, want: &toml::Value) -> bool {
    let same = |key: &str| have.get(key) == want.get(key);
    if (have.get("url").is_some() && same("url"))
        || (have.get("command").is_some() && same("command") && same("args"))
    {
        return true;
    }
    let unnamed = |entry: &toml::Value| {
        let mut table = entry.as_table().cloned().unwrap_or_default();
        table.remove("name");
        table
    };
    unnamed(have) == unnamed(want)
}

/// Set one value, keeping the key's comments and the value's trailing comment.
fn set_item(document: &mut dyn TableLike, key: &str, item: &Item) {
    if let (Some(existing), Some(value)) = (
        document.get_mut(key).and_then(Item::as_value_mut),
        item.as_value(),
    ) {
        let decor = existing.decor().clone();
        *existing = value.clone();
        *existing.decor_mut() = decor;
        return;
    }
    document.remove(key);
    document.insert(key, detached(item));
}

/// Copy an item without its position in the document it came from, so it is
/// written after its neighbours in the operator's file.
fn detached(item: &Item) -> Item {
    match item {
        Item::Table(table) => Item::Table(detached_table(table)),
        Item::ArrayOfTables(tables) => {
            Item::ArrayOfTables(tables.iter().map(detached_table).collect())
        }
        other => other.clone(),
    }
}

fn detached_table(source: &Table) -> Table {
    let mut table = Table::new();
    table.set_implicit(source.is_implicit());
    for (key, item) in source {
        table.insert(key, detached(item));
    }
    table
}

#[cfg(test)]
#[path = "config_render_tests.rs"]
mod tests;
