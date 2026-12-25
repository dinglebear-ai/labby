//! Writes a changed gateway configuration into the operator's `config.toml`.
//!
//! Only values that differ from what the file already means are edited. The
//! file header, comments, formatting, settings left at their default and keys
//! this version does not know stay as the operator wrote them.

use serde::Serialize;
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
    let current = toml::Table::try_from(parse(raw)?)?;
    let desired = toml::Table::try_from(candidate)?;
    let source: DocumentMut = toml::to_string(candidate)?.parse()?;

    let (header, body) = split_file_header(raw);
    let original: DocumentMut = body.parse()?;
    let finish = |mut document: DocumentMut| {
        for key in explicit {
            if !document.contains_key(key)
                && let Some(item) = source.get(key)
            {
                document.insert(key, detached(item));
            }
        }
        let body = document.to_string();
        // A header that ends the file may lack its final newline.
        let separator = if header.is_empty() || header.ends_with('\n') || body.is_empty() {
            ""
        } else {
            "\n"
        };
        format!("{header}{separator}{body}")
    };

    let owned = |table: &toml::Table| {
        table
            .iter()
            .filter(|(key, _)| owned_keys.contains(&key.as_str()))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect::<toml::Table>()
    };
    let (current, desired) = (owned(&current), owned(&desired));

    let mut edited = original.clone();
    merge_table(edited.as_table_mut(), &current, &desired, source.as_table());
    let edited = finish(edited);
    if parse(&edited)
        .ok()
        .and_then(|config| toml::Table::try_from(config).ok())
        .is_some_and(|config| owned(&config) == desired)
    {
        return Ok(edited);
    }

    // The file spells a changed section in a way that cannot be edited in
    // place, such as reordered entries. Replace the changed sections whole.
    let mut replaced = original;
    for key in owned_keys {
        if current.get(*key) != desired.get(*key) {
            replaced.remove(key);
            if let Some(item) = source.get(key) {
                replaced.insert(key, detached(item));
            }
        }
    }
    Ok(finish(replaced))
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

    let mut unused: Vec<bool> = vec![true; current.len()];
    let mut matches: Vec<Option<usize>> = desired
        .iter()
        .map(|want| {
            let found = (0..current.len()).find(|&index| {
                unused[index]
                    && match (current[index].get("name"), want.get("name")) {
                        (Some(have), Some(want)) => have == want,
                        _ => current[index] == *want,
                    }
            })?;
            unused[found] = false;
            Some(found)
        })
        .collect();
    // An entry that kept its place under a new name was renamed.
    if current.len() == desired.len() {
        for (index, found) in matches.iter_mut().enumerate() {
            if found.is_none() && unused[index] {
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
