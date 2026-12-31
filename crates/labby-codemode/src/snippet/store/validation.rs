use super::markdown::javascript_block;
use super::*;

pub(super) fn snippet_metadata_fields(
    metadata: Option<SnippetFrontmatter>,
) -> (
    Option<String>,
    Vec<String>,
    BTreeMap<String, SnippetInputSpec>,
    Option<SnippetToolDeclarations>,
) {
    metadata
        .map(|metadata| {
            (
                Some(metadata.description),
                metadata.tags,
                metadata.inputs,
                metadata.tools,
            )
        })
        .unwrap_or_default()
}

pub(super) fn validate_snippet_body_structure(name: &str, body: &str) -> Result<(), ToolError> {
    validate_snippet_source_structure(name, body, SnippetSourceFormat::Markdown).map(|_| ())
}

pub(super) fn validate_snippet_source_structure(
    name: &str,
    body: &str,
    format: SnippetSourceFormat,
) -> Result<Option<SnippetFrontmatter>, ToolError> {
    if body.len() > MAX_SNIPPET_FILE_BYTES {
        return Err(ToolError::InvalidParam {
            message: format!("snippet file exceeds {MAX_SNIPPET_FILE_BYTES} bytes"),
            param: "body".to_string(),
        });
    }
    let metadata = frontmatter(body)?;
    if let Some(metadata) = &metadata {
        if metadata.name != name {
            return Err(ToolError::InvalidParam {
                message: format!(
                    "frontmatter name `{}` does not match snippet name `{name}`",
                    metadata.name
                ),
                param: "name".to_string(),
            });
        }
    }
    let code = if metadata.is_some() || format == SnippetSourceFormat::Markdown && is_markdown(body)
    {
        extract_javascript_block(body)?
    } else {
        body.trim().to_string()
    };
    if code.len() > MAX_SNIPPET_CODE_BYTES {
        return Err(ToolError::InvalidParam {
            message: format!("snippet code exceeds {MAX_SNIPPET_CODE_BYTES} bytes"),
            param: "body".to_string(),
        });
    }
    Ok(metadata)
}

/// Validate snippet source size, syntax, and frontmatter/name consistency.
pub fn validate_snippet_body(name: &str, body: &str) -> Result<(), ToolError> {
    validate_snippet_body_structure(name, body)?;
    let code = if has_frontmatter(body) || is_markdown(body) {
        extract_javascript_block(body)?
    } else {
        body.trim().to_string()
    };
    validate_snippet_code(&code)
}

/// Validate executable snippet JavaScript against the Code Mode source-size contract.
pub fn validate_snippet_code(code: &str) -> Result<(), ToolError> {
    validate_snippet_code_by(code, crate::snippet_check::start_deadline())
}

/// [`validate_snippet_code`], waiting until `start_deadline` for its turn.
pub(super) fn validate_snippet_code_by(
    code: &str,
    start_deadline: Instant,
) -> Result<(), ToolError> {
    let code = normalize_snippet_code(code);
    if code.is_empty() {
        return Err(ToolError::InvalidParam {
            message: "snippet code is empty".to_string(),
            param: "body".to_string(),
        });
    }
    if !(code.starts_with("async ") && code.contains("=>")) {
        return Err(ToolError::InvalidParam {
            message:
                "snippet code must be an async arrow function, e.g. async () => ({ ok: true })"
                    .to_string(),
            param: "body".to_string(),
        });
    }

    // This closes the gap where a string could satisfy the cheap
    // `async`/`=>` envelope check but still fail only when a real Code Mode
    // execution tried to parse it.
    crate::snippet_check::check(code, start_deadline)
}

/// Strip the opening `---` frontmatter delimiter line, tolerating both LF and
/// CRLF endings. Windows checkouts (and Windows-authored user snippets) carry
/// `---\r\n`, which a bare `strip_prefix("---\n")` would miss — silently
/// dropping the snippet's frontmatter and making built-ins undiscoverable.
fn strip_frontmatter_open(body: &str) -> Option<&str> {
    body.strip_prefix("---\n")
        .or_else(|| body.strip_prefix("---\r\n"))
}

/// Parse optional YAML snippet frontmatter from a Markdown snippet body.
pub fn frontmatter(body: &str) -> Result<Option<SnippetFrontmatter>, ToolError> {
    let Some(rest) = strip_frontmatter_open(body) else {
        return Ok(None);
    };
    let Some(raw) = frontmatter_block(rest) else {
        return Err(ToolError::InvalidParam {
            message: "snippet frontmatter starts with --- but is not closed".to_string(),
            param: "body".to_string(),
        });
    };
    let mut name = None;
    let mut description = None;
    let mut tags = Vec::new();
    let mut tools = None;
    let lines: Vec<&str> = raw.lines().collect();
    let mut inputs = BTreeMap::new();
    let mut i = 0;
    while i < lines.len() {
        let raw_line = lines[i];
        if raw_line.starts_with("  ") {
            i += 1;
            continue;
        }
        let line = raw_line.trim();
        if let Some((key, value)) = line.split_once(':')
            && key.trim() == "tools"
        {
            if tools.is_some() {
                return Err(tool_declarations::invalid(
                    "frontmatter tools must not be repeated",
                ));
            }
            let (parsed, next) = tool_declarations::parse(&lines, i + 1, value.trim())?;
            tools = Some(parsed);
            i = next;
            continue;
        }
        if line == "inputs:" {
            let (parsed, next) = parse_inputs_block(&lines, i + 1)?;
            inputs = parsed;
            i = next;
            continue;
        }
        let line = line.trim();
        if line.is_empty() {
            i += 1;
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            return Err(ToolError::InvalidParam {
                message: format!("invalid frontmatter line `{line}`"),
                param: "body".to_string(),
            });
        };
        let value = value.trim();
        match key.trim() {
            "name" => (name, i) = parse_text(value, &lines, i + 1),
            "description" => (description, i) = parse_text(value, &lines, i + 1),
            "tags" => (tags, i) = parse_tags(value, &lines, i + 1)?,
            _ => i += 1,
        }
    }
    let name = required_frontmatter_field(name, "name")?;
    let description = required_frontmatter_field(description, "description")?;
    Ok(Some(SnippetFrontmatter {
        tools,
        name,
        description,
        tags,
        inputs,
    }))
}

fn frontmatter_block(rest: &str) -> Option<String> {
    let mut raw = Vec::new();
    for line in rest.lines() {
        if line.trim_end_matches('\r') == "---" {
            return Some(raw.join("\n"));
        }
        raw.push(line.trim_end_matches('\r'));
    }
    None
}

pub(super) fn has_frontmatter(body: &str) -> bool {
    strip_frontmatter_open(body).is_some()
}

fn required_frontmatter_field(value: Option<String>, field: &str) -> Result<String, ToolError> {
    let Some(value) = value.filter(|v| !v.trim().is_empty()) else {
        return Err(ToolError::InvalidParam {
            message: format!("snippet frontmatter requires `{field}`"),
            param: "body".to_string(),
        });
    };
    Ok(value)
}

/// The lines from `start` that belong to the key above them.
fn indented<'a, 'b>(lines: &'a [&'b str], start: usize) -> &'a [&'b str] {
    let end = lines[start..]
        .iter()
        .position(|line| !line.trim().is_empty() && !line.starts_with("  "))
        .map_or(lines.len(), |len| start + len);
    &lines[start..end]
}

/// Read a text value whose first line is `value`, and which may go on in the
/// indented lines from `start`: YAML's `>` folds them and `|` keeps them.
/// Returns the line after it too.
fn parse_text(value: &str, lines: &[&str], start: usize) -> (Option<String>, usize) {
    let block = indented(lines, start);
    let next = start + block.len();
    let style = value.split('#').next().unwrap_or_default().trim_end();
    let is_block = style.starts_with(['>', '|'])
        && style[1..]
            .chars()
            .all(|ch| matches!(ch, '+' | '-' | '0'..='9'));
    if !is_block {
        let text = fold(std::iter::once(value).chain(block.iter().map(|line| line.trim())));
        return (Some(parse_scalar(&text)), next);
    }
    let indent = block
        .iter()
        .find(|line| !line.trim().is_empty())
        .map_or(0, |line| line.len() - line.trim_start().len());
    let block = block
        .iter()
        .map(|line| line.get(indent..).unwrap_or_default().trim_end());
    let text = if style.starts_with('|') {
        block.collect::<Vec<_>>().join("\n")
    } else {
        fold(block)
    };
    (Some(text.trim().to_string()), next)
}

/// Join lines as YAML folds them: a line break is a space, and each blank line
/// is a line break. Lines that are indented further stay on their own.
fn fold<'a>(lines: impl Iterator<Item = &'a str>) -> String {
    let mut text = String::new();
    let mut blank = 0;
    let mut alone = false;
    for line in lines {
        if line.is_empty() {
            blank += 1;
            continue;
        }
        let was_alone = std::mem::replace(&mut alone, line.starts_with(' '));
        if !text.is_empty() {
            match blank {
                0 if alone || was_alone => text.push('\n'),
                0 => text.push(' '),
                _ => text.push_str(&"\n".repeat(blank)),
            }
        }
        blank = 0;
        text.push_str(line);
    }
    text
}

/// Read `tags`: a list in brackets, or one tag on each `- ` line from `start`.
/// Returns the line after it too.
fn parse_tags(
    value: &str,
    lines: &[&str],
    start: usize,
) -> Result<(Vec<String>, usize), ToolError> {
    let invalid = || ToolError::InvalidParam {
        message: "frontmatter `tags` must be a list, as in `[one, two]`".to_string(),
        param: "body".to_string(),
    };
    let tag = |text: &str| text.trim().trim_matches('"').to_string();
    if value.is_empty() || value.starts_with('#') {
        let mut tags = Vec::new();
        let mut next = start;
        for line in &lines[start..] {
            let item = line.trim();
            if let Some(item) = item.strip_prefix("- ") {
                tags.push(tag(item.split(" #").next().unwrap_or_default()));
            } else if !item.is_empty() && !item.starts_with('#') {
                if line.starts_with([' ', '\t']) {
                    return Err(invalid());
                }
                break;
            }
            next += 1;
        }
        tags.retain(|tag| !tag.is_empty());
        return Ok((tags, next));
    }
    let block = indented(lines, start);
    let value = fold(std::iter::once(value).chain(block.iter().map(|line| line.trim())));
    let inner = value
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .ok_or_else(invalid)?;
    let tags = inner
        .split(',')
        .map(tag)
        .filter(|tag| !tag.is_empty())
        .collect();
    Ok((tags, start + block.len()))
}

pub(super) fn render_user_snippet_body(
    name: &str,
    body: &str,
    description: Option<&str>,
) -> Result<String, ToolError> {
    if has_frontmatter(body) {
        return Ok(body.to_string());
    }
    let description = description
        .filter(|value| !value.trim().is_empty())
        .map(sanitize_frontmatter_scalar)
        .unwrap_or_else(|| "User snippet".to_string());
    let code = if is_markdown(body) {
        extract_javascript_block(body)?
    } else {
        body.trim().to_string()
    };
    validate_snippet_code(&code)?;
    Ok(format!(
        "---\nname: {name}\ndescription: {description}\ntags: []\n---\n\n{}",
        javascript_block(&code)
    ))
}

pub(super) fn sanitize_frontmatter_scalar(value: &str) -> String {
    let sanitized = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if sanitized.is_empty() {
        "User snippet".to_string()
    } else {
        sanitized.replace('"', "'")
    }
}

fn parse_scalar(value: &str) -> String {
    serde_json::from_str::<String>(value).unwrap_or_else(|_| value.trim_matches('"').to_string())
}
