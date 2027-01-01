//! The media type that an artifact is stored with.

use crate::error::ToolError;

const DEFAULT_CONTENT_TYPE: &str = "text/plain";
/// Upper bound on the `content_type` metadata string.
///
/// This is the one artifact field that *does* reach the model: unlike `content`
/// (written to disk, never returned), `content_type` rides the receipt back into
/// the execution response and the truncation marker. So it gets a context-bound
/// cap; a snippet can't bloat the response with a megabyte `contentType`.
const MAX_CONTENT_TYPE_BYTES: usize = 256;

/// Whether `value` is a content type an artifact receipt accepts as is.
pub(crate) fn is_valid_content_type(value: &str) -> bool {
    normalize_content_type(Some(value)).is_ok_and(|normalized| normalized == value)
}

/// Normalize and validate the artifact receipt `content_type`.
///
/// The receipt (and the truncation marker) carry this string into the model's
/// context, so unlike the on-disk content it needs a small fixed cap and a
/// conservative media-type grammar.
pub(super) fn normalize_content_type(content_type: Option<&str>) -> Result<String, ToolError> {
    let Some(value) = content_type else {
        return Ok(DEFAULT_CONTENT_TYPE.to_string());
    };
    if value.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(invalid_content_type(
            "artifact content_type must not contain ASCII control characters",
        ));
    }

    let trimmed = value.trim_matches(' ');
    if trimmed.is_empty() {
        return Ok(DEFAULT_CONTENT_TYPE.to_string());
    }
    if trimmed.len() > MAX_CONTENT_TYPE_BYTES {
        return Err(ToolError::InvalidParam {
            message: format!(
                "artifact content_type is {} bytes; maximum is {MAX_CONTENT_TYPE_BYTES} bytes",
                trimmed.len(),
            ),
            param: "content_type".to_string(),
        });
    }
    if !trimmed.is_ascii() {
        return Err(invalid_content_type(
            "artifact content_type must be ASCII type/subtype",
        ));
    }
    if trimmed.bytes().any(|byte| byte.is_ascii_whitespace()) {
        return Err(invalid_content_type(
            "artifact content_type must not contain embedded whitespace",
        ));
    }

    let Some((media_type, subtype)) = trimmed.split_once('/') else {
        return Err(invalid_content_type(
            "artifact content_type must use type/subtype syntax",
        ));
    };
    if media_type.is_empty() || subtype.is_empty() || subtype.contains('/') {
        return Err(invalid_content_type(
            "artifact content_type must use type/subtype syntax",
        ));
    }
    if !media_type.bytes().all(is_content_type_token_char)
        || !subtype.bytes().all(is_content_type_token_char)
    {
        return Err(invalid_content_type(
            "artifact content_type must contain only token characters",
        ));
    }

    Ok(trimmed.to_string())
}

fn invalid_content_type(message: impl Into<String>) -> ToolError {
    ToolError::InvalidParam {
        message: message.into(),
        param: "content_type".to_string(),
    }
}

fn is_content_type_token_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#' | b'$' | b'&' | b'^' | b'_' | b'.' | b'+' | b'-'
        )
}
