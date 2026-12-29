//! The marks that shell integration leaves in a terminal's output, and what
//! they say: where the shell is, and which commands it runs.
//!
//! AHP keeps them out of `terminal/data`, and has actions of its own for what
//! they say. Three sequences count as such marks: OSC 7 (the folder), OSC 133
//! (FinalTerm's, which many shells and prompts write) and OSC 633 (VS Code's).
//! All others are the program's and stay.
//!
//! Any program can print a mark. The integration that Labby gives a shell
//! signs each of its marks with a secret of that terminal, and once such a
//! mark came, no other counts. Without it, what a mark says is no more than
//! what a program printed, as the whole output is.

use std::path::{Component, Path, PathBuf};
use std::time::Instant;

use serde_json::{Value, json};

use crate::host::dispatchable::uri_path;

/// Most bytes kept of one mark.
const LONGEST: usize = 16 << 10;
/// Longest path that a mark can name.
const LONGEST_PATH: usize = 4096;
/// How marks start.
const STARTS: [&[u8]; 3] = [b"\x1b]7;", b"\x1b]133;", b"\x1b]633;"];

/// A piece of output.
#[derive(Debug, PartialEq, Eq)]
enum Piece {
    Text(String),
    /// What stands between the escape's `]` and the mark's end.
    Mark(Vec<u8>),
}

/// Takes output apart, whole characters and marks only.
#[derive(Default)]
struct Decoder {
    /// The start of a character or a mark whose rest has not come yet.
    held: Vec<u8>,
}

impl Decoder {
    fn pieces(&mut self, bytes: &[u8]) -> Vec<Piece> {
        self.held.extend_from_slice(bytes);
        let held = std::mem::take(&mut self.held);
        let mut pieces = Vec::new();
        let mut kept = Vec::with_capacity(held.len());
        let mut rest = held.as_slice();
        while let Some(at) = rest.iter().position(|byte| *byte == 0x1b) {
            kept.extend_from_slice(&rest[..at]);
            rest = &rest[at..];
            match mark(rest) {
                Mark::Whole { length, body } => {
                    pieces.extend(text(std::mem::take(&mut kept)));
                    pieces.extend(body.map(|body| Piece::Mark(body.to_vec())));
                    rest = &rest[length..];
                }
                Mark::Started => {
                    // Of a longer one, only how it goes on is needed.
                    self.held = rest[..rest.len().min(LONGEST)].to_vec();
                    if rest.len() > LONGEST && rest.ends_with(b"\x1b") {
                        self.held.push(0x1b);
                    }
                    rest = &[];
                }
                Mark::No => {
                    kept.push(rest[0]);
                    rest = &rest[1..];
                }
            }
        }
        kept.extend_from_slice(rest);
        if self.held.is_empty() {
            let whole = kept.len() - unfinished(&kept);
            self.held = kept.split_off(whole);
        }
        pieces.extend(text(kept));
        pieces
    }

    /// What was held back when the output ended, but for a mark.
    fn end(&mut self) -> Option<Piece> {
        let held = std::mem::take(&mut self.held);
        let is_mark = STARTS.iter().any(|start| held.starts_with(start));
        text(held).filter(|_| !is_mark)
    }
}

fn text(bytes: Vec<u8>) -> Option<Piece> {
    let text = String::from_utf8_lossy(&bytes);
    (!text.is_empty()).then(|| Piece::Text(text.into_owned()))
}

enum Mark<'a> {
    No,
    Started,
    /// It takes `length` bytes. One that something else cut short has no body.
    Whole {
        length: usize,
        body: Option<&'a [u8]>,
    },
}

/// Whether `bytes`, which start with an escape, start with a mark.
fn mark(bytes: &[u8]) -> Mark<'_> {
    if STARTS.iter().any(|start| start.starts_with(bytes)) {
        return Mark::Started;
    }
    if !STARTS.iter().any(|start| bytes.starts_with(start)) {
        return Mark::No;
    }
    let end = bytes.iter().enumerate().skip(1).find_map(|(at, byte)| {
        let body = Some(&bytes[2..at.max(2).min(LONGEST)]);
        match (byte, bytes.get(at + 1)) {
            (0x07, _) => Some((at + 1, body)),
            (0x1b, Some(b'\\')) => Some((at + 2, body)),
            // Another escape ends it unfinished, as terminals have it.
            (0x1b, Some(_)) => Some((at, None)),
            _ => None,
        }
    });
    end.map_or(Mark::Started, |(length, body)| Mark::Whole { length, body })
}

/// How many bytes at the end of `bytes` start a character without ending it.
fn unfinished(bytes: &[u8]) -> usize {
    (1..=bytes.len().min(3))
        .find(|back| bytes[bytes.len() - back] & 0b1100_0000 != 0b1000_0000)
        .filter(|back| {
            let length = match bytes[bytes.len() - back] {
                0b1100_0000..=0b1101_1111 => 2,
                0b1110_0000..=0b1110_1111 => 3,
                0b1111_0000..=0b1111_0111 => 4,
                _ => 1,
            };
            *back < length
        })
        .unwrap_or(0)
}

/// What clients are to be told, in order.
#[derive(Debug, PartialEq)]
pub(super) enum Step {
    /// An AHP action.
    Action(Value),
    /// The shell says it is in this folder now.
    Folder(PathBuf),
}

/// Reads a terminal's output.
pub(super) struct Reader {
    decoder: Decoder,
    /// What the shell's integration signs its marks with, if Labby gave it one.
    secret: Option<String>,
    /// A signed mark came, so others count no more.
    signed: bool,
    /// Clients know that this shell tells of its commands.
    detects: bool,
    /// The command line that is about to run.
    line: Option<String>,
    /// The command that runs, and since when.
    running: Option<(String, Instant)>,
    commands: u64,
    /// `None` when it said one that was not found.
    folder: Option<PathBuf>,
}

impl Reader {
    /// For a shell that starts in `folder`.
    pub(super) fn new(folder: &Path, secret: Option<String>) -> Self {
        Self {
            decoder: Decoder::default(),
            secret,
            signed: false,
            detects: false,
            line: None,
            running: None,
            commands: 0,
            folder: Some(folder.to_owned()),
        }
    }

    pub(super) fn read(&mut self, bytes: &[u8]) -> Vec<Step> {
        let pieces = self.decoder.pieces(bytes);
        self.steps(pieces)
    }

    /// The folder of a [`Step::Folder`] was not found, so clients were not told:
    /// should the shell say it again, that is news.
    pub(super) fn not_found(&mut self, folder: &Path) {
        self.folder.take_if(|last| last == folder);
    }

    /// The output is over.
    pub(super) fn end(&mut self) -> Vec<Step> {
        let left = self.decoder.end();
        let mut steps = self.steps(left);
        // The shell went with it, as with `exec` or `exit`, and said no more.
        steps.extend(self.finished(None));
        steps
    }

    fn steps(&mut self, pieces: impl IntoIterator<Item = Piece>) -> Vec<Step> {
        let mut steps = Vec::new();
        // Marks that say nothing new do not cut the output up.
        let mut shown = String::new();
        for piece in pieces {
            match piece {
                Piece::Text(text) => shown.push_str(&text),
                Piece::Mark(body) => {
                    let told = self.told(&body);
                    if !told.is_empty() {
                        steps.extend(data(std::mem::take(&mut shown)));
                        steps.extend(told);
                    }
                }
            }
        }
        steps.extend(data(shown));
        steps
    }

    /// What a mark says that is news.
    fn told(&mut self, body: &[u8]) -> Vec<Step> {
        let mut fields: Vec<&[u8]> = body.split(|byte| *byte == b';').collect();
        let secret = self.secret.as_deref().map(str::as_bytes);
        if secret.is_some() && fields.len() > 2 && fields.last().copied() == secret {
            fields.pop();
            self.signed = true;
        } else if self.signed {
            return Vec::new();
        }
        match fields[..] {
            [b"7", ..] => {
                let uri = String::from_utf8_lossy(&body[2..]);
                self.moved(folder_of(&uri))
            }
            [_, b"A" | b"B", ..] => {
                // A prompt, so whatever ran is over.
                let over = self.finished(None);
                self.detected().into_iter().chain(over).collect()
            }
            [_, b"C", ref more @ ..] => {
                let over = self.finished(None);
                let line = self.line.take().or_else(|| line_in(more));
                let news = self.detected().into_iter().chain(over);
                news.chain([self.started(&line.unwrap_or_default())])
                    .collect()
            }
            [_, b"D", ref more @ ..] => {
                let code = more.first().and_then(|code| std::str::from_utf8(code).ok());
                let code = code.and_then(|code| code.parse().ok());
                self.finished(code).into_iter().collect()
            }
            [b"633", b"E", line, ..] => {
                self.line = Some(plain(&unescape(line)));
                Vec::new()
            }
            [b"633", b"P", property, ..] => {
                let folder = property.strip_prefix(b"Cwd=").map(unescape);
                let folder = folder.and_then(|folder| String::from_utf8(folder).ok());
                self.moved(folder.map(PathBuf::from))
            }
            _ => Vec::new(),
        }
    }

    fn detected(&mut self) -> Option<Step> {
        let news = !std::mem::replace(&mut self.detects, true);
        news.then(|| Step::Action(json!({"type": "terminal/commandDetectionAvailable"})))
    }

    fn started(&mut self, line: &str) -> Step {
        self.commands += 1;
        let id = format!("command-{}", self.commands);
        self.running = Some((id.clone(), Instant::now()));
        Step::Action(json!({
            "type": "terminal/commandExecuted",
            "commandId": id,
            "commandLine": line,
            "timestamp": jiff::Timestamp::now().as_millisecond(),
        }))
    }

    fn finished(&mut self, code: Option<i64>) -> Option<Step> {
        let (id, since) = self.running.take()?;
        let took = i64::try_from(since.elapsed().as_millis()).unwrap_or(i64::MAX);
        let mut finished = json!({
            "type": "terminal/commandFinished", "commandId": id, "durationMs": took,
        });
        if let Some(code) = code {
            finished["exitCode"] = json!(code);
        }
        Some(Step::Action(finished))
    }

    fn moved(&mut self, folder: Option<PathBuf>) -> Vec<Step> {
        let folder = folder.filter(|folder| {
            let up = |part: Component<'_>| part == Component::ParentDir;
            let length = folder.as_os_str().len();
            let odd = folder.to_string_lossy().contains(char::is_control);
            folder.is_absolute()
                && length <= LONGEST_PATH
                && !odd
                && !folder.components().any(up)
                && Some(folder) != self.folder.as_ref()
        });
        folder.map_or_else(Vec::new, |folder| {
            self.folder = Some(folder.clone());
            vec![Step::Folder(folder)]
        })
    }
}

fn data(text: String) -> Option<Step> {
    (!text.is_empty()).then(|| Step::Action(json!({"type": "terminal/data", "data": text})))
}

/// The command line in the fields of an OSC 133 `C`, where fish puts it.
fn line_in(fields: &[&[u8]]) -> Option<String> {
    let line = fields
        .iter()
        .find_map(|field| field.strip_prefix(b"cmdline_url="))?;
    let mut decoded = Vec::with_capacity(line.len());
    let mut rest = line;
    while let Some((&byte, after)) = rest.split_first() {
        let coded = (byte == b'%').then(|| hex(after)).flatten();
        decoded.push(coded.unwrap_or(byte));
        rest = coded.map_or(after, |_| &after[2..]);
    }
    Some(plain(&decoded))
}

/// A value of an OSC 633, where `\\` stands for a backslash and `\x3b` for the
/// byte of that number.
fn unescape(value: &[u8]) -> Vec<u8> {
    let mut plain = Vec::with_capacity(value.len());
    let mut rest = value;
    while let Some((&byte, after)) = rest.split_first() {
        let (byte, taken) = match (byte, after) {
            (b'\\', [b'\\', ..]) => (b'\\', 1),
            (b'\\', [b'x', coded @ ..]) => hex(coded).map_or((byte, 0), |coded| (coded, 3)),
            _ => (byte, 0),
        };
        plain.push(byte);
        rest = &after[taken..];
    }
    plain
}

/// The byte that the first two digits name.
fn hex(digits: &[u8]) -> Option<u8> {
    let digits = std::str::from_utf8(digits.get(..2)?).ok()?;
    let plain = digits.bytes().all(|digit| digit.is_ascii_hexdigit());
    u8::from_str_radix(digits, 16).ok().filter(|_| plain)
}

/// A command line for people to read: text, with nothing that moves a cursor.
fn plain(line: &[u8]) -> String {
    let line = String::from_utf8_lossy(line);
    let shown = |c: &char| !c.is_control() || matches!(c, '\n' | '\t');
    line.chars().filter(shown).collect()
}

/// The folder of an OSC 7, when it is on this machine: a shell that somebody
/// opened on another one from here also says where it is.
fn folder_of(uri: &str) -> Option<PathBuf> {
    let named = uri.strip_prefix("file://")?;
    let (host, path) = named.split_at(named.find('/')?);
    let here = host.is_empty()
        || host.eq_ignore_ascii_case("localhost")
        || own_name().is_some_and(|own| host.eq_ignore_ascii_case(&own));
    uri_path(path).filter(|_| here)
}

/// The machine's name, as its shells put it in an OSC 7.
#[cfg(unix)]
fn own_name() -> Option<String> {
    let system = rustix::system::uname();
    system.nodename().to_str().ok().map(str::to_owned)
}

/// Labby runs no terminals here.
#[cfg(not(unix))]
fn own_name() -> Option<String> {
    None
}

#[cfg(test)]
mod tests;
