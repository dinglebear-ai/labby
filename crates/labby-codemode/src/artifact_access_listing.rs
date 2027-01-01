//! Which artifacts a caller's listing names, and in which runs to look.

use super::*;

/// Whether a run's metadata names an artifact that is not an automatic copy.
/// Runs from before the marker tell it by their records alone.
pub(crate) fn holds_deliberate(metadata: &Path) -> bool {
    if metadata.join(DELIBERATE_MARKER).exists() {
        return true;
    }
    let Ok(entries) = std::fs::read_dir(metadata) else {
        return false;
    };
    let (mut records, mut copies) = (0_usize, 0_usize);
    for name in entries.flatten().map(|entry| entry.file_name()) {
        let name = name.to_string_lossy();
        records += usize::from(name.ends_with(".json"));
        copies += usize::from(name.ends_with(AUTOMATIC_ENDING));
    }
    records > copies
}

pub(super) async fn scan_listing(store: &Path) -> Result<cache::Listing, ToolError> {
    let root = store.to_owned();
    let (mut owners, legacy, (incomplete, automatic_incomplete)) =
        tokio::task::spawn_blocking(move || {
            // Runs of automatic copies must not push the others out.
            let mut runs = std::collections::BTreeSet::new();
            let mut automatic_runs = std::collections::BTreeSet::new();
            let mut automatic_incomplete = false;
            let mut owners = std::collections::BTreeMap::<String, cache::Owned>::new();
            let mut legacy = Vec::new();
            let mut incomplete = false;
            let dirs = match std::fs::read_dir(&root) {
                Ok(dirs) => dirs,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Ok((owners, legacy, (false, false)));
                }
                Err(_) => return Err(unavailable()),
            };
            for dir in dirs {
                let dir = dir.map_err(|_| unavailable())?;
                if let Some(run) = dir
                    .file_name()
                    .to_str()
                    .and_then(|s| Ulid::from_string(s).ok())
                {
                    let (group, cut) = if holds_deliberate(&dir.path().join(METADATA_DIR)) {
                        (&mut runs, &mut incomplete)
                    } else {
                        (&mut automatic_runs, &mut automatic_incomplete)
                    };
                    group.insert(run);
                    if group.len() > 1000 {
                        group.pop_first();
                        *cut = true;
                    }
                }
            }
            // Automatic artifacts are many, so they must not use up what the
            // others are counted against.
            let (mut deliberate, mut automatic) = (1000usize, 1000usize);
            runs.append(&mut automatic_runs);
            for run in runs.into_iter().rev() {
                let path = root.join(run.to_string()).join(METADATA_DIR);
                if reject_existing_symlink_ancestors(&root, &path).is_err() {
                    continue;
                }
                let Ok(entries) = std::fs::read_dir(path) else {
                    continue;
                };
                let mut names = Vec::new();
                let mut marked = std::collections::HashSet::new();
                let mut owner_marker = None;
                for entry in entries {
                    let entry = entry.map_err(|_| unavailable())?;
                    let name = entry.file_name();
                    let Some(name) = name.to_str() else { continue };
                    if let Some(artifact) = name.strip_suffix(".json") {
                        names.push(artifact.to_owned());
                    } else if let Some(artifact) = name.strip_suffix(AUTOMATIC_ENDING) {
                        marked.insert(artifact.to_owned());
                    } else if name.len() == 64 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
                    {
                        owner_marker = Some(name.to_owned());
                    }
                }
                let mut ids = cache::Owned::default();
                for name in names {
                    let id = format!("{run}:{name}");
                    let (kept, left, cut) = if marked.contains(&name) {
                        (
                            &mut ids.automatic,
                            &mut automatic,
                            &mut automatic_incomplete,
                        )
                    } else {
                        (&mut ids.deliberate, &mut deliberate, &mut incomplete)
                    };
                    if *left == 0 {
                        *cut = true;
                        continue;
                    }
                    *left -= 1;
                    kept.push(id);
                }
                if let Some(owner) = owner_marker {
                    // The marker accelerates discovery only. list() verifies each returned receipt.
                    let known = owners.entry(owner).or_default();
                    known.deliberate.extend(ids.deliberate);
                    known.automatic.extend(ids.automatic);
                } else {
                    legacy.extend(ids.deliberate);
                }
            }
            Ok((owners, legacy, (incomplete, automatic_incomplete)))
        })
        .await
        .map_err(|_| unavailable())??;
    for id in legacy {
        if let Ok((_, record)) = read_record(store, &id).await {
            owners.entry(record.owner).or_default().deliberate.push(id);
        }
    }
    for ids in owners.values_mut() {
        ids.deliberate.sort_unstable();
        ids.automatic.sort_unstable();
    }
    Ok(cache::Listing {
        owners,
        incomplete,
        automatic_incomplete,
    })
}

/// `marker` names the runs to look in; only artifacts of `owner` are listed.
pub(super) async fn list(
    store: &Path,
    owner: &str,
    marker: &str,
    params: &Value,
) -> Result<Value, ToolError> {
    let limit = params
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(25)
        .clamp(1, 100) as usize;
    let cursor = params.get("cursor").and_then(Value::as_str).unwrap_or("");
    let cell = cache::listing(store);
    let listing = cell.get_or_try_init(|| scan_listing(store)).await?;
    let automatic = params
        .get("include_automatic")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let owned = listing.owners.get(marker);
    let mut ids: Vec<(&str, bool)> = owned
        .iter()
        .flat_map(|owned| &owned.deliberate)
        .map(|id| (id.as_str(), false))
        .collect();
    if automatic {
        let more = owned.iter().flat_map(|owned| &owned.automatic);
        ids.extend(more.map(|id| (id.as_str(), true)));
        ids.sort_unstable();
    }
    let incomplete = listing.incomplete || (automatic && listing.automatic_incomplete);
    let mut rows = Vec::new();
    let start = ids.partition_point(|(id, _)| *id <= cursor);
    for (id, automatic) in &ids[start..] {
        if let Ok((_, record)) = record(store, id, owner).await {
            let mut row = serde_json::to_value(record.receipt).map_err(|_| unavailable())?;
            row.as_object_mut()
                .ok_or_else(unavailable)?
                .remove("absolute_path");
            if *automatic {
                row["automatic"] = true.into();
            }
            rows.push(row);
            if rows.len() > limit {
                break;
            }
        }
    }
    let next = if rows.len() > limit {
        rows.truncate(limit);
        rows.last().and_then(|r| r.get("artifact_id")).cloned()
    } else {
        None
    };
    Ok(json!({"artifacts": rows, "next_cursor": next, "incomplete": incomplete}))
}
