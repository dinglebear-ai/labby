use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use super::{
    BUILTIN_DIRECTORY, BUILTIN_FILES, SnippetDiagnostic, SnippetInfo, SnippetList, SnippetSource,
    SnippetSourceFormat, cache, find_snippet_file, has_snippet_extension, io_error,
    read_snippet_body, switches, user_snippet_dir, validate_snippet_name,
};
use crate::error::ToolError;

/// List user and built-in snippets, marking built-ins shadowed by user overrides.
pub fn list_snippets(lab_home: &Path, builtin_dir: &Path) -> Result<Vec<SnippetInfo>, ToolError> {
    Ok(list_snippets_with_diagnostics(lab_home, builtin_dir)?.snippets)
}

/// List snippets with failures; invalid user overrides still shadow built-ins.
pub fn list_snippets_with_diagnostics(
    lab_home: &Path,
    builtin_dir: &Path,
) -> Result<SnippetList, ToolError> {
    let mut list = SnippetList {
        snippets: Vec::new(),
        diagnostics: Vec::new(),
        diagnostics_omitted: 0,
        incomplete: None,
    };
    // One wait for the whole list, however many snippets need a check.
    let start_deadline = crate::snippet_check::start_deadline();
    let user_dir = user_snippet_dir(lab_home);
    let user_names = collect_snippets(&user_dir, SnippetSource::User, start_deadline, &mut list)?;
    collect_snippets(
        builtin_dir,
        SnippetSource::Builtin,
        start_deadline,
        &mut list,
    )?;

    let off = match switches::switched_off(lab_home) {
        Ok(off) => Some(off),
        Err(error) => {
            // Not kept, so repairing the file is enough to bring them back.
            tracing::warn!(error = %error, "treating every snippet as turned off");
            list.incomplete
                .get_or_insert_with(|| error.user_message().to_string());
            None
        }
    };
    let is_on = |name: &str| off.as_ref().is_some_and(|off| !off.contains(name));
    for skipped in &mut list.diagnostics {
        skipped.agent_access = is_on(&skipped.name);
    }
    for snippet in &mut list.snippets {
        snippet.agent_access = is_on(&snippet.name);
        snippet.shadowed =
            snippet.source == SnippetSource::Builtin && user_names.contains(&snippet.name);
    }
    list.snippets.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| source_rank(a.source).cmp(&source_rank(b.source)))
    });
    Ok(list)
}

fn collect_snippets(
    dir: &Path,
    source: SnippetSource,
    start_deadline: Instant,
    list: &mut SnippetList,
) -> Result<std::collections::HashSet<String>, ToolError> {
    let mut names = std::collections::HashSet::new();
    let paths: Box<dyn Iterator<Item = Result<PathBuf, ToolError>> + '_> = if dir
        == Path::new(BUILTIN_DIRECTORY)
    {
        Box::new(BUILTIN_FILES.iter().map(|(name, _)| Ok(dir.join(name))))
    } else {
        if !dir.exists() {
            return Ok(names);
        }
        let entries = fs::read_dir(dir).map_err(|e| io_error("read snippets directory", dir, e))?;
        Box::new(entries.filter_map(|entry| match entry {
            Ok(entry) if entry.path().is_file() => Some(Ok(entry.path())),
            Ok(_) => None,
            Err(error) => Some(Err(io_error("read snippets directory entry", dir, error))),
        }))
    };
    for path in paths {
        let path = path?;
        if !has_snippet_extension(&path) {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if validate_snippet_name(stem).is_err() {
            continue;
        }
        names.insert(stem.to_string());
        // Discovery must describe the same effective extension as resolution.
        if find_snippet_file(dir, stem).as_deref() != Some(path.as_path()) {
            if list.diagnostics.len() < 128 {
                list.diagnostics.push(SnippetDiagnostic {
                    name: stem.to_string(),
                    path,
                    source,
                    message:
                        "inactive duplicate snippet extension; resolution uses the preferred extension"
                            .into(),
                    agent_access: true,
                });
            } else {
                list.diagnostics_omitted += 1;
            }
            continue;
        }
        let format = if path.extension().and_then(|extension| extension.to_str()) == Some("js") {
            SnippetSourceFormat::JavaScript
        } else {
            SnippetSourceFormat::Markdown
        };
        let metadata = read_snippet_body(&path)
            .and_then(|body| cache::metadata(stem, &body, source, format, start_deadline));
        if let Err(error) = &metadata
            && list.incomplete.is_none()
            && cache::may_pass_next_time(error)
            && !denied_until_permissions_change(&path)
        {
            list.incomplete = Some(format!("snippet `{stem}`: {}", error.user_message()));
        }
        let (description, tags, inputs, tools, content_digest) = match metadata {
            Ok(metadata) => metadata,
            Err(error) => {
                if list.diagnostics.len() < 128 {
                    list.diagnostics.push(SnippetDiagnostic {
                        name: stem.to_string(),
                        path,
                        source,
                        // List is public discovery: never expose source excerpts or raw I/O errors.
                        message: format!(
                            "snippet could not be loaded ({}); use admin validation for details",
                            error.kind()
                        ),
                        agent_access: true,
                    });
                } else {
                    list.diagnostics_omitted += 1;
                }
                continue;
            }
        };
        list.snippets.push(SnippetInfo {
            content_digest: Some(content_digest),
            tools,
            name: stem.to_string(),
            description,
            tags,
            inputs,
            source,
            path,
            shadowed: false,
            agent_access: true,
        });
    }
    Ok(names)
}

/// Whether only a new mode or owner can make this file readable. A symlink does
/// not count, because its own mode says nothing about its target.
fn denied_until_permissions_change(path: &Path) -> bool {
    cfg!(unix)
        && fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file())
        && fs::File::open(path)
            .is_err_and(|error| error.kind() == std::io::ErrorKind::PermissionDenied)
}

const fn source_rank(source: SnippetSource) -> u8 {
    match source {
        SnippetSource::User => 0,
        SnippetSource::Builtin => 1,
    }
}
