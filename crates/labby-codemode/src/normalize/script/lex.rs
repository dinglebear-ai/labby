//! Where the pieces of a script end.

/// What ends a line in JavaScript. A `//` comment or a regular expression
/// ends there, and a statement may.
pub(super) const LINE_ENDS: [char; 4] = ['\n', '\r', '\u{2028}', '\u{2029}'];

/// Skip whitespace and comments from `at`: where the next token starts, and
/// whether it starts on a later line.
pub(in crate::normalize) fn skip_blank(code: &str, mut at: usize) -> (usize, bool) {
    let mut newline = false;
    loop {
        let rest = &code[at..];
        let blank = if rest.starts_with("//") {
            rest.find(LINE_ENDS).unwrap_or(rest.len())
        } else if let Some(comment) = rest.strip_prefix("/*") {
            // The `*` that opens it cannot close it too, as in `/*/`.
            comment.find("*/").map_or(rest.len(), |end| end + 4)
        } else {
            rest.find(|ch: char| !ch.is_whitespace())
                .unwrap_or(rest.len())
        };
        if blank == 0 {
            return (at, newline);
        }
        newline |= rest[..blank].contains(LINE_ENDS);
        at += blank;
    }
}

/// Every operator of the language is ASCII, so another character that is not
/// blank belongs to a name: a letter, or a mark that combines with one.
pub(super) fn is_word(ch: char) -> bool {
    if ch.is_ascii() {
        return ch.is_ascii_alphanumeric() || matches!(ch, '_' | '$' | '#' | '\\');
    }
    !ch.is_whitespace() && ch != '\u{feff}'
}

/// The length of the string that starts `rest`. One left open ends at its line.
pub(super) fn string_len(rest: &str, quote: char) -> usize {
    let mut chars = rest.char_indices().skip(1);
    while let Some((index, ch)) = chars.next() {
        match ch {
            '\\' => {
                // A line that goes on may end with two characters.
                if chars.next().is_some_and(|(_, ch)| ch == '\r')
                    && rest[index + 2..].starts_with('\n')
                {
                    chars.next();
                }
            }
            // The other two line ends may stand in a string.
            '\n' | '\r' => return index,
            _ if ch == quote => return index + 1,
            _ => {}
        }
    }
    rest.len()
}

/// The length of the regular expression that starts `rest`, flags included.
/// `None` when no `/` closes it on its line.
pub(super) fn regex_len(rest: &str) -> Option<usize> {
    let mut chars = rest.char_indices().skip(1);
    let mut in_class = false;
    while let Some((index, ch)) = chars.next() {
        match ch {
            '\\' => {
                chars.next().filter(|(_, ch)| !LINE_ENDS.contains(ch))?;
            }
            _ if LINE_ENDS.contains(&ch) => return None,
            '[' => in_class = true,
            ']' => in_class = false,
            '/' if !in_class => {
                let flags = &rest[index + 1..];
                let end = flags.find(|ch: char| !is_word(ch)).unwrap_or(flags.len());
                return Some(index + 1 + end);
            }
            _ => {}
        }
    }
    None
}
