//! Fenced blocks in snippet sources.

use crate::error::ToolError;

/// The backticks that open a fenced block, and the block's language.
fn opening_fence(line: &str) -> Option<(usize, &str)> {
    let line = line.trim();
    let info = line.trim_start_matches('`');
    let ticks = line.len() - info.len();
    (ticks >= 3 && !info.contains('`'))
        .then(|| (ticks, info.split_whitespace().next().unwrap_or_default()))
}

/// Whether `source` keeps its script in a fenced block. A bare script may hold
/// one too, in a template string.
pub(super) fn is_markdown(source: &str) -> bool {
    let mut before = 0;
    for line in source.split_inclusive('\n') {
        if opening_fence(line).is_some() {
            let before = &source[..before];
            return !(before.trim_start().starts_with("async ") && before.contains("=>"));
        }
        before += line.len();
    }
    false
}

/// Extract the first fenced JavaScript block from a Markdown snippet.
pub fn extract_javascript_block(source: &str) -> Result<String, ToolError> {
    let mut lines = source.lines();
    while let Some(line) = lines.next() {
        let Some((ticks, language)) = opening_fence(line) else {
            continue;
        };
        let mut body = Vec::new();
        // Only a line of at least as many backticks closes a block.
        let closed = lines.by_ref().any(|line| {
            let fence = line.trim();
            let closes = fence.len() >= ticks && fence.bytes().all(|byte| byte == b'`');
            if !closes {
                body.push(line);
            }
            closes
        });
        if closed && matches!(language, "js" | "javascript") {
            return Ok(body.join("\n").trim().to_string());
        }
    }

    Err(ToolError::InvalidParam {
        message: "snippet markdown must contain a fenced ```js or ```javascript block".to_string(),
        param: "body".to_string(),
    })
}

/// Put `code` in a JavaScript block whose fence no line of it can close.
pub(super) fn javascript_block(code: &str) -> String {
    let longest = code
        .lines()
        .map(|line| {
            let line = line.trim_start();
            line.len() - line.trim_start_matches('`').len()
        })
        .max()
        .unwrap_or_default();
    let fence = "`".repeat(3.max(longest + 1));
    format!("{fence}js\n{code}\n{fence}\n")
}
