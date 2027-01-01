//! Makes server-sent events digestible for `sse-stream`.
//!
//! The WHATWG format says to ignore unknown fields and to let the last of a
//! repeated `event`, `id` or `retry` win. `sse-stream` 0.2 ends the stream with
//! an error instead. rmcp 3.17 works around that inside its own HTTP client,
//! which Labby doesn't use, so this does the same for Labby's.

use bytes::Bytes;
use futures::{Stream, TryStreamExt as _};

/// Rewrite a byte stream whose size is already capped: `data` lines pass in
/// order, and only the last valid `event`, `id` and `retry` of an event remain.
pub(super) fn normalize<E>(
    stream: impl Stream<Item = Result<Bytes, E>>,
) -> impl Stream<Item = Result<Bytes, E>> {
    let mut fields = SseFields::default();
    stream.map_ok(move |chunk| fields.push(&chunk))
}

#[derive(Default)]
struct SseFields {
    /// The unfinished line. The caller's per-event cap bounds it.
    partial: Vec<u8>,
    started: bool,
    after_cr: bool,
    event: Option<Vec<u8>>,
    id: Option<Vec<u8>>,
    retry: Option<Vec<u8>>,
}

impl SseFields {
    fn push(&mut self, chunk: &[u8]) -> Bytes {
        let mut output = Vec::new();
        for part in chunk.split_inclusive(|byte| matches!(byte, b'\r' | b'\n')) {
            if std::mem::take(&mut self.after_cr) && part == b"\n" {
                continue;
            }
            let Some((end @ (b'\r' | b'\n'), line)) = part.split_last() else {
                self.partial.extend_from_slice(part);
                continue;
            };
            self.after_cr = *end == b'\r';
            self.partial.extend_from_slice(line);
            let line = std::mem::take(&mut self.partial);
            self.line(&line, &mut output);
        }
        Bytes::from(output)
    }

    fn line(&mut self, line: &[u8], output: &mut Vec<u8>) {
        let line = if std::mem::replace(&mut self.started, true) {
            line
        } else {
            line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(line)
        };
        if line.is_empty() {
            for field in [self.event.take(), self.id.take(), self.retry.take()]
                .into_iter()
                .flatten()
            {
                output.extend_from_slice(&field);
            }
            output.push(b'\n');
            return;
        }
        // Bytes stay as they are, so the caller's cap holds for the output too,
        // and text that is not UTF-8 still fails in the parser.
        let (name, value) = match line.iter().position(|byte| *byte == b':') {
            Some(colon) => (&line[..colon], &line[colon + 1..]),
            None => (line, &[][..]),
        };
        let field = match name {
            b"data" => {
                output.extend_from_slice(b"data:");
                output.extend_from_slice(value);
                output.push(b'\n');
                return;
            }
            b"event" => &mut self.event,
            b"id" if !value.contains(&0) => &mut self.id,
            b"retry" if is_retry(value) => &mut self.retry,
            // Comments have an empty name.
            _ => return,
        };
        *field = Some([name, b":", value, b"\n"].concat());
    }
}

fn is_retry(value: &[u8]) -> bool {
    let digits = value.strip_prefix(b" ").unwrap_or(value);
    digits.iter().all(u8::is_ascii_digit)
        && std::str::from_utf8(digits).is_ok_and(|digits| digits.parse::<u64>().is_ok())
}

#[cfg(test)]
#[path = "sse_fields_tests.rs"]
mod tests;
