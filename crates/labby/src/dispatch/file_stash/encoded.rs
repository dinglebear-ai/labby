//! Base64 that was saved as text: agents that cannot send bytes paste it.
//!
//! A whole file is stored as the file it is. What cannot be told for sure, such
//! as one part of several, stays the text it was, with a word on a better way.

use super::*;
use base64::Engine as _;

pub(super) const KEEP_BASE64_PARAM: ParamSpec = ParamSpec {
    name: "keep_base64",
    ty: "boolean",
    required: false,
    description: "Save base64 as the text it is. By default a whole picture, PDF, or archive in base64 is saved as that file",
};

/// What a saver of base64 is told when it was kept as text.
pub(super) const HINT: &str = "This looks like part of a file in base64. To store a file from a disk, call stash.upload_link and send the file itself to that address, in one piece (curl -T file URL). To store one made in a script, use stash.save_file";

/// Shortest text that is taken for base64, and for part of a file in it.
const LEAST_FILE: usize = 64;
const LEAST_PART: usize = 1024;

/// A file found in a text.
#[derive(Debug, Eq, PartialEq)]
pub(super) struct Found {
    pub bytes: Vec<u8>,
    pub content_type: &'static str,
    ending: &'static str,
}

/// `text` without a `data:` prefix and the line breaks that tools put in, when
/// what is left can be base64.
pub(super) fn bare(text: &str) -> Option<String> {
    let text = text.trim();
    let text = match text.strip_prefix("data:") {
        Some(rest) => rest.split_once(";base64,")?.1,
        None => text,
    };
    let text: String = text.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let body = text.trim_end_matches('=');
    let alphabet = |byte: u8| byte.is_ascii_alphanumeric() || b"+/-_".contains(&byte);
    (text.len() - body.len() <= 2 && body.bytes().all(alphabet)).then_some(text)
}

pub(super) fn decode(bare: &str) -> Option<Vec<u8>> {
    use base64::engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD};
    let body = bare.trim_end_matches('=');
    STANDARD_NO_PAD
        .decode(body)
        .or_else(|_| URL_SAFE_NO_PAD.decode(body))
        .ok()
}

/// The bytes of a file that was given as base64. Its padding must be right, as
/// that is what shows most texts that were cut; the URL-safe alphabet is often
/// written without any.
pub(super) fn decode_given(bare: &str) -> Option<Vec<u8>> {
    let url_safe = bare.contains(['-', '_']) && !bare.ends_with('=');
    (url_safe || bare.len().is_multiple_of(4))
        .then(|| decode(bare))
        .flatten()
}

/// The whole file that `text` is the base64 of, if it is one that says what it
/// is and where it ends. The first part of several is no whole file.
pub(super) fn whole_file(text: &str) -> Option<Found> {
    let bare = bare(text).filter(|bare| bare.len() >= LEAST_FILE)?;
    let bytes = decode(&bare)?;
    let near_end = |mark: &[u8], within: usize| {
        let tail = &bytes[bytes.len().saturating_sub(within)..];
        tail.windows(mark.len()).any(|window| window == mark)
    };
    let (content_type, ending, whole) = match (pictures::picture_type(&bytes), bytes.as_slice()) {
        (Some("image/png"), all) => ("image/png", "png", all.ends_with(b"IEND\xaeB`\x82")),
        (Some("image/jpeg"), all) => ("image/jpeg", "jpg", all.ends_with(b"\xff\xd9")),
        (Some("image/gif"), all) => ("image/gif", "gif", all.ends_with(b";")),
        (Some(_), [_, _, _, _, a, b, c, d, ..]) => {
            let said = u32::from_le_bytes([*a, *b, *c, *d]) as usize;
            ("image/webp", "webp", bytes.len() == said.saturating_add(8))
        }
        (None, [b'%', b'P', b'D', b'F', b'-', ..]) => {
            ("application/pdf", "pdf", near_end(b"%%EOF", 1024))
        }
        // Its directory is at the end, before a comment of at most 64 KiB.
        (None, [b'P', b'K', 3, 4, ..]) => (
            "application/zip",
            "zip",
            near_end(b"PK\x05\x06", 22 + 64 * 1024),
        ),
        _ => return None,
    };
    whole.then_some(Found {
        bytes,
        content_type,
        ending,
    })
}

/// Whether `text` reads like base64 and nothing a person would write.
pub(super) fn looks_encoded(text: &str) -> bool {
    text.len() >= LEAST_PART
        && bare(text).is_some_and(|bare| {
            let has = |kind: fn(&u8) -> bool| bare.as_bytes().iter().any(|byte| kind(byte));
            has(u8::is_ascii_uppercase) && has(u8::is_ascii_lowercase) && has(u8::is_ascii_digit)
        })
}

impl Found {
    /// `filename` as it fits the file, and the type to store it with: a name
    /// such as `shot.b64` or `shot.txt` was that of the text.
    pub(super) fn named(&self, filename: &str) -> (String, Option<&'static str>) {
        let ending = |name: &str| {
            let (_, ending) = name.rsplit_once('.')?;
            Some(ending.to_ascii_lowercase())
        };
        let mut name = filename.trim();
        while let Some("b64" | "base64" | "txt" | "text" | "md") = ending(name).as_deref() {
            name = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
        }
        let name = if name.is_empty() { "file" } else { name };
        let known = mime_guess::from_path(name).first_raw();
        // Office documents and many others are archives inside.
        if self.ending == "zip" && known.is_some_and(is_archive) {
            return (name.to_owned(), None);
        }
        let name = if known == Some(self.content_type) {
            name.to_owned()
        } else {
            format!("{name}.{}", self.ending)
        };
        (name, Some(self.content_type))
    }
}

/// Whether files of TYPE are ZIP archives inside.
fn is_archive(content_type: &str) -> bool {
    content_type.starts_with("application/vnd.")
        || content_type.ends_with("+zip")
        || matches!(
            content_type,
            "application/zip"
                | "application/java-archive"
                | "application/x-xpinstall"
                | "application/octet-stream"
        )
}

#[cfg(test)]
mod tests;
