//! Tolerant reading of an installation dotenv file, and lossless rewriting of
//! one credential assignment in it.

use std::cell::Cell;
use std::io::{self, Read};
use std::path::Path;
use std::rc::Rc;

/// The assignments of the dotenv file at `path` that can be read, in file order.
///
/// Lines that do not parse or are not UTF-8 are skipped. Any other read error
/// ends the iteration: the parser would return the same error on every step
/// (for a directory at `path`, for example) and never reach the end.
pub fn valid_assignments(path: &Path) -> impl Iterator<Item = (String, String)> + use<> {
    dotenvy::from_path_iter(path)
        .into_iter()
        .flatten()
        .take_while(|entry| match entry {
            Err(dotenvy::Error::Io(error)) => error.kind() == io::ErrorKind::InvalidData,
            _ => true,
        })
        .filter_map(Result::ok)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidDotenv;

/// Describe a dotenv `error` for an operator without repeating file contents.
///
/// The parser's own message quotes the text it stopped at, which can be every
/// assignment after an unclosed quote. This names only the variable and, when
/// `raw` is the text that failed, its line.
#[must_use]
pub fn describe_error(error: &dotenvy::Error, raw: Option<&str>) -> String {
    let text = match error {
        dotenvy::Error::LineParse(text, _) => text,
        dotenvy::Error::Io(error) => return error.to_string(),
        _ => return "invalid value".to_owned(),
    };
    // The reported text is one logical line, so it can start with the blank and
    // comment lines above the assignment and span the lines after it.
    let skipped = text
        .split_inclusive('\n')
        .take_while(|line| {
            let line = line.trim_start();
            line.is_empty() || line.starts_with('#')
        })
        .map(str::len)
        .sum::<usize>();
    let assignment = &text[skipped..];
    let line = raw
        .filter(|_| !assignment.trim().is_empty())
        .and_then(|raw| Some((raw, line_offset(raw, text)?)))
        .map(|(raw, start)| raw[..start + skipped].matches('\n').count() + 1);
    let mut detail = match (assignment_name(assignment), line) {
        (Some(name), Some(line)) => format!("line {line}, key `{name}`"),
        (Some(name), None) => format!("key `{name}`"),
        (None, Some(line)) => format!("line {line}"),
        (None, None) => "a line".to_owned(),
    };
    detail.push_str(" is not a valid assignment; check for a missing quote or `=`");
    detail
}

/// Where the whole lines `text` start in `raw`.
fn line_offset(raw: &str, text: &str) -> Option<usize> {
    let mut start = 0;
    raw.split_inclusive('\n').find_map(|line| {
        let offset = start;
        start += line.len();
        let rest = raw[offset..].strip_prefix(text)?;
        (rest.is_empty() || text.ends_with('\n') || rest.starts_with(['\r', '\n']))
            .then_some(offset)
    })
}

/// [`describe_error`] for a file on disk, prefixed with its path.
#[must_use]
pub fn describe_file_error(path: &std::path::Path, error: &dotenvy::Error) -> String {
    let raw = std::fs::read_to_string(path).ok();
    format!(
        "{}: {}",
        path.display(),
        describe_error(error, raw.as_deref())
    )
}

/// The variable `assignment` sets. Only an upper-case environment name before a
/// `=` counts, so a stray value on a line of its own is never taken for one.
fn assignment_name(assignment: &str) -> Option<&str> {
    let (name, _) = assignment.split_once('=')?;
    let name = name.trim();
    let name = name
        .strip_prefix("export")
        .filter(|rest| rest.starts_with(char::is_whitespace))
        .map_or(name, str::trim);
    let mut bytes = name.bytes();
    let starts = bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_uppercase() || byte == b'_');
    (starts && bytes.all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_'))
        .then_some(name)
}

/// Replace/remove complete assignments for one key, preserving unrelated bytes.
/// `replacement` is a caller-encoded complete assignment without a line ending.
/// Invalid input is rejected before a caller writes, without retaining secrets
/// in an error. Parsed values are discarded; the original bytes are preserved.
pub fn rewrite_key(
    raw: &str,
    key: &str,
    replacement: Option<&str>,
) -> Result<String, InvalidDotenv> {
    let position = Rc::new(Cell::new(0));
    let reader = PhysicalLineReader {
        bytes: raw.as_bytes(),
        position: Rc::clone(&position),
    };
    let mut output = String::with_capacity(raw.len());
    let mut previous_end = 0;
    let mut inserted = false;
    for entry in dotenvy::from_read_iter(reader) {
        let (name, _) = entry.map_err(|_| InvalidDotenv)?;
        let end = position.get();
        let consumed = &raw[previous_end..end];
        // The iterator skips leading comments/blank lines before yielding an
        // assignment. Retain that prefix independently of the selected key.
        let prefix_len = consumed
            .split_inclusive('\n')
            .take_while(|line| {
                let trimmed = line.trim_start();
                trimmed.is_empty() || trimmed.starts_with('#')
            })
            .map(str::len)
            .sum::<usize>();
        output.push_str(&consumed[..prefix_len]);
        let assignment = &consumed[prefix_len..];
        if crate::helpers::environment_names_equal(&name, key) {
            if !inserted && let Some(replacement) = replacement {
                output.push_str(replacement);
                if assignment.ends_with("\r\n") {
                    output.push_str("\r\n");
                } else if assignment.ends_with('\n') {
                    output.push('\n');
                }
                inserted = true;
            }
        } else {
            output.push_str(assignment);
        }
        previous_end = end;
    }
    output.push_str(&raw[previous_end..]);
    if !inserted && let Some(replacement) = replacement {
        if !output.is_empty() && !output.ends_with('\n') {
            output.push('\n');
        }
        output.push_str(replacement);
        output.push('\n');
    }
    Ok(output)
}

/// Prevent BufReader prefetch from advancing the recorded position into the
/// next physical line. dotenvy's own logical-line parser decides how many
/// physical lines belong to an assignment, including its quote/comment rules.
struct PhysicalLineReader<'a> {
    bytes: &'a [u8],
    position: Rc<Cell<usize>>,
}

impl Read for PhysicalLineReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let start = self.position.get();
        let available = (self.bytes.len() - start).min(buffer.len());
        let remaining = &self.bytes[start..start + available];
        let line_len = remaining
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(remaining.len(), |end| end + 1);
        let count = line_len;
        buffer[..count].copy_from_slice(&remaining[..count]);
        self.position.set(start + count);
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn describe(raw: &str) -> String {
        let error = dotenvy::from_read_iter(raw.as_bytes())
            .find_map(Result::err)
            .expect("text must not parse");
        describe_error(&error, Some(raw))
    }

    #[test]
    fn described_error_names_line_and_key_without_file_contents() {
        let raw = "FIRST=ok\n# note\nexport GITHUB_TOKEN=\"value-one\nSECOND=value-two\nTHIRD=value-three\n";
        let described = describe(raw);
        assert!(
            described.starts_with("line 3, key `GITHUB_TOKEN` "),
            "{described}"
        );
        for hidden in ["value-one", "SECOND", "value-two", "value-three"] {
            assert!(!described.contains(hidden), "{described}");
        }
    }

    #[test]
    fn described_error_finds_the_failing_line_past_similar_ones() {
        let described = describe("TOKEN=set\r\nX=TOKEN\r\n\r\nTOKEN\r\n");
        assert!(described.starts_with("line 4 is not"), "{described}");
    }

    #[test]
    fn described_error_never_takes_a_stray_value_for_a_name() {
        for raw in [
            "stray-value-without-equals\n",
            "aBcDeF0123 x=\"y\n",
            "abcdef==\"tail\n",
            "=\"tail\n",
        ] {
            let described = describe(raw);
            assert!(
                described.starts_with("line 1 is not"),
                "{raw:?}: {described}"
            );
        }
    }

    #[test]
    fn valid_assignments_skip_bad_lines_and_keep_file_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        std::fs::write(&path, b"A=1\nnot an assignment\nB=\xff\nA=2\nC=3\n").unwrap();
        let found: Vec<_> = valid_assignments(&path).collect();
        let expected = [("A", "1"), ("A", "2"), ("C", "3")];
        assert_eq!(
            found,
            expected.map(|(key, value)| (key.to_owned(), value.to_owned()))
        );
        std::fs::remove_file(&path).unwrap();
        assert_eq!(valid_assignments(&path).count(), 0, "missing file");
    }

    /// A container bind mount of a missing file leaves a directory at `.env`.
    #[cfg(unix)]
    #[test]
    fn valid_assignments_end_when_the_path_is_a_directory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(valid_assignments(&path).count()));
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(20)), Ok(0));
    }

    #[test]
    fn logical_dotenv_restore_uses_parser_comment_and_quote_boundaries() {
        let unrelated = "NOTE=value  # '\nTOKEN=inside\n'\n";
        let raw = format!("{unrelated}TOKEN=old\n");
        assert_eq!(
            rewrite_key(&raw, "TOKEN", Some("TOKEN=new")).unwrap(),
            format!("{unrelated}TOKEN=new\n")
        );
    }

    #[test]
    fn logical_dotenv_restore_recognizes_literal_export_key() {
        assert_eq!(rewrite_key("export =old\n", "export", None).unwrap(), "");
        assert_eq!(
            rewrite_key("export =old\n", "export", Some("export=new")).unwrap(),
            "export=new\n"
        );
    }

    #[test]
    fn logical_dotenv_restore_rejects_unfinished_substitution() {
        assert_eq!(
            rewrite_key("NOTE=${UNFINISHED\nTOKEN=old\n", "TOKEN", Some("TOKEN=new")),
            Err(InvalidDotenv)
        );
    }

    #[test]
    fn logical_dotenv_restore_preserves_line_endings_and_trailing_comments() {
        let raw = "# prefix\r\nTOKEN=abc\r\n# trailing ' ";
        assert_eq!(rewrite_key(raw, "TOKEN", Some("TOKEN=abc")).unwrap(), raw);
        assert_eq!(
            rewrite_key("TOKEN=abc", "TOKEN", Some("TOKEN=abc")).unwrap(),
            "TOKEN=abc"
        );
        assert_eq!(
            rewrite_key(raw, "TOKEN", None).unwrap(),
            "# prefix\r\n# trailing ' "
        );
    }

    #[test]
    fn logical_dotenv_restore_handles_large_unicode_lines_without_prefetch() {
        let unrelated = format!("NOTE='{}'\n", "é".repeat(10000));
        let raw = format!("{unrelated}TOKEN=old\nKEEP=last");
        assert_eq!(
            rewrite_key(&raw, "TOKEN", Some("TOKEN=new")).unwrap(),
            format!("{unrelated}TOKEN=new\nKEEP=last")
        );
    }

    #[cfg(windows)]
    #[test]
    fn logical_dotenv_restore_canonicalizes_windows_key_aliases() {
        assert_eq!(
            rewrite_key(
                "Labby_Token=old\nLABBY_TOKEN=duplicate\n",
                "LABBY_TOKEN",
                Some("LABBY_TOKEN=new")
            )
            .unwrap(),
            "LABBY_TOKEN=new\n"
        );
    }
}
