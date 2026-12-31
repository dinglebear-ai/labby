//! Two pictures side by side: what an agent needs to tell before from after.
//!
//! No picture is decoded here. The answer says whether the files hold the same
//! bytes and the same number of pixels, and the agent looks at both pictures
//! itself.

use super::*;
use base64::Engine as _;

pub(super) const COMPARE_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "file_id",
        ty: "string",
        required: true,
        description: "The picture from before; shown first",
    },
    ParamSpec {
        name: "other_file_id",
        ty: "string",
        required: true,
        description: "The picture from after; shown second",
    },
    OWNER_KIND_PARAM,
    OWNER_ID_PARAM,
];

/// One side of a comparison.
#[derive(Debug, Serialize)]
pub(crate) struct ComparedPicture {
    pub file_id: String,
    pub display_name: String,
    /// What the bytes are, which need not be the type the file was saved as.
    pub content_type: &'static str,
    pub size_bytes: u64,
    /// Pixels, when the picture's header says so plainly.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

#[derive(Debug, Serialize)]
pub(crate) struct PictureData {
    pub mime_type: &'static str,
    pub data: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct CompareView {
    /// The two files hold the same bytes.
    pub identical: bool,
    pub same_type: bool,
    /// Same width and height. False when either is not known.
    pub same_size: bool,
    pub before: ComparedPicture,
    pub after: ComparedPicture,
    /// Both pictures as base64, `before` first. Only for the MCP adapter, which
    /// takes them out of the result and sends them as pictures.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pictures: Vec<PictureData>,
}

impl FileStashService {
    /// Compare two pictures that `principal` may read. `with_pictures` adds
    /// the pictures themselves, for a surface that can show them.
    pub(super) async fn compare(
        &self,
        principal: &PrincipalId,
        file_id: &str,
        other_file_id: &str,
        with_pictures: bool,
    ) -> Result<CompareView, ToolError> {
        // Check both IDs before either file is read.
        validate_id(file_id, "file_id")?;
        validate_id(other_file_id, "other_file_id")?;
        // One after the other: downloads share a small budget, and the first
        // file is closed before the second is opened.
        let (before, before_type, before_bytes) = self
            .picture(principal, file_id, "stash.compare", "file_id")
            .await?;
        let (after, after_type, after_bytes) = self
            .picture(principal, other_file_id, "stash.compare", "other_file_id")
            .await?;
        let before_pixels = dimensions(before_type, &before_bytes);
        let after_pixels = dimensions(after_type, &after_bytes);
        let side = |file: FileView, content_type, pixels: Option<(u32, u32)>| ComparedPicture {
            file_id: file.file_id,
            display_name: file.display_name,
            content_type,
            size_bytes: file.size_bytes,
            width: pixels.map(|(width, _)| width),
            height: pixels.map(|(_, height)| height),
        };
        let encoded = |mime_type, bytes: &[u8]| PictureData {
            mime_type,
            data: base64::engine::general_purpose::STANDARD.encode(bytes),
        };
        Ok(CompareView {
            identical: before_bytes == after_bytes,
            same_type: before_type == after_type,
            same_size: before_pixels.is_some() && before_pixels == after_pixels,
            pictures: if with_pictures {
                vec![
                    encoded(before_type, &before_bytes),
                    encoded(after_type, &after_bytes),
                ]
            } else {
                Vec::new()
            },
            before: side(before, before_type, before_pixels),
            after: side(after, after_type, after_pixels),
        })
    }
}

/// Width and height in pixels, read from the header of a picture of type
/// `mime_type`. Nothing in the file is trusted: every read is bounds-checked,
/// and a header that is cut short, odd, or names no pixels gives `None`.
fn dimensions(mime_type: &str, bytes: &[u8]) -> Option<(u32, u32)> {
    let (width, height) = match mime_type {
        "image/png" => png_dimensions(bytes)?,
        "image/jpeg" => jpeg_dimensions(bytes)?,
        "image/gif" => (u32::from(le16(bytes, 6)?), u32::from(le16(bytes, 8)?)),
        "image/webp" => webp_dimensions(bytes)?,
        _ => return None,
    };
    (width > 0 && height > 0).then_some((width, height))
}

fn le16(bytes: &[u8], at: usize) -> Option<u16> {
    let pair = bytes.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes([pair[0], pair[1]]))
}

fn be16(bytes: &[u8], at: usize) -> Option<u16> {
    let pair = bytes.get(at..at.checked_add(2)?)?;
    Some(u16::from_be_bytes([pair[0], pair[1]]))
}

fn be32(bytes: &[u8], at: usize) -> Option<u32> {
    let four = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes([four[0], four[1], four[2], four[3]]))
}

/// A PNG starts with its 8-byte signature and then the IHDR chunk: a length,
/// the name, and the width and height.
fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.get(12..16)? != b"IHDR" {
        return None;
    }
    Some((be32(bytes, 16)?, be32(bytes, 20)?))
}

/// A JPEG is a run of segments. The frame header (a start-of-frame segment)
/// holds the height and then the width.
fn jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut at = 2;
    loop {
        if *bytes.get(at)? != 0xff {
            return None;
        }
        let marker = *bytes.get(at + 1)?;
        match marker {
            // Padding before a marker.
            0xff => at += 1,
            // Markers that stand alone, with no length after them.
            0x01 | 0xd0..=0xd8 => at += 2,
            // The picture's data or its end came before any frame header.
            0xd9 | 0xda => return None,
            // Start of frame; 0xc4, 0xc8 and 0xcc are other tables.
            0xc0..=0xcf if !matches!(marker, 0xc4 | 0xc8 | 0xcc) => {
                return Some((
                    u32::from(be16(bytes, at + 7)?),
                    u32::from(be16(bytes, at + 5)?),
                ));
            }
            _ => {
                let length = usize::from(be16(bytes, at + 2)?);
                if length < 2 {
                    return None;
                }
                at = at.checked_add(2 + length)?;
            }
        }
    }
}

/// This format names its pixels in its first chunk, in one of three layouts.
fn webp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    match bytes.get(12..16)? {
        // Lossy: a 3-byte frame tag, a start code, then 14 bits each.
        b"VP8 " => {
            if bytes.get(23..26)? != [0x9d, 0x01, 0x2a] {
                return None;
            }
            Some((
                u32::from(le16(bytes, 26)? & 0x3fff),
                u32::from(le16(bytes, 28)? & 0x3fff),
            ))
        }
        // Lossless: a signature byte, then 14 bits each, stored less one.
        b"VP8L" => {
            let packed = bytes.get(20..25)?;
            if packed[0] != 0x2f {
                return None;
            }
            let bits = u32::from_le_bytes([packed[1], packed[2], packed[3], packed[4]]);
            Some(((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1))
        }
        // Extended: flags, then 24 bits each, stored less one.
        b"VP8X" => {
            let canvas = bytes.get(24..30)?;
            let le24 =
                |at: usize| u32::from_le_bytes([canvas[at], canvas[at + 1], canvas[at + 2], 0]) + 1;
            Some((le24(0), le24(3)))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests;
