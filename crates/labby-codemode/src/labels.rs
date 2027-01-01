//! Labels one Code Mode run touched: what its tools were marked as, and what
//! the answers it read were labelled.
//!
//! A label is a claim. Every record therefore keeps who made it
//! ([`LabelSource`]), and a run's report never turns a missing label into a
//! statement that data is public or that a call can be undone.
//!
//! The envelope is the Tool Annotations Interest Group's experimental
//! `io.modelcontextprotocol/data-labels`, which only says where labels sit.
//! Each scheme defines its own values, so this module combines the schemes it
//! knows and reports every other scheme's value as it came.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::approval::ApprovalPage;

mod schemes;

use schemes::schemes_of;
pub use schemes::{envelope_schemes, is_scheme_id, says_impossible};

/// Labels on what a request returned: a result or a content block.
pub const DATA_LABELS_KEY: &str = "io.modelcontextprotocol/data-labels";
/// Two yes/no flags: `sensitive` and `untrusted`.
pub const BASIC_SCHEME: &str = "basic.v1";
/// `class` plus regulatory scopes.
pub const DATA_CLASS_SCHEME: &str = "data-class.v1";
/// FIDES information-flow control: `integrity` and `confidentiality`.
pub const FIDES_SCHEME: &str = "ifc.fides.v1";
/// What calling a tool does to the world, on its definition.
pub const ACTION_METADATA_KEY: &str = "io.modelcontextprotocol/action-metadata";
/// Labby's own scheme for a tool: `{"undo": "impossible"}` or
/// `{"undo": "possible"}`.
pub const UNDO_SCHEME: &str = "ai.dinglebear.labby.undo.v1";

/// Most distinct labels one run reports.
const MAX_RECORDS: usize = 64;
/// Most labels listed from one server, so that it cannot crowd out the others.
const MAX_SERVER_RECORDS: usize = 24;
const MAX_SERVER_BYTES: usize = 3 * 1024;
/// Room in both limits that only labels of this Labby, its settings, and those
/// about calls that cannot be undone may use.
const KEPT_RECORDS: usize = 16;
const KEPT_BYTES: usize = 2 * 1024;
/// Most schemes read from one envelope.
const MAX_SCHEMES: usize = 16;
/// Most bytes one run's records take together, as JSON.
const MAX_RECORD_BYTES: usize = 8 * 1024;
/// Largest scheme value kept.
const MAX_VALUE_BYTES: usize = 2048;
/// Most content blocks scanned for labels of their own.
const MAX_BLOCKS: usize = 1024;
/// Most values kept in one combined list.
const MAX_LIST: usize = 16;
const MAX_LIST_ITEM_BYTES: usize = 64;
/// After this many refusals a run asks nothing more.
const MAX_REFUSALS: usize = 3;
/// Longest tool id, URI or prompt name kept in a record.
const MAX_ON_CHARS: usize = 256;

/// Who says so.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "from", content = "name", rename_all = "snake_case")]
pub enum LabelSource {
    /// A connected server's own claim. Labby has not checked it.
    Server(String),
    /// Labby, about its own tools and data.
    Labby,
    /// The person who runs Labby, in its settings.
    Settings,
    /// Some connected server; the name in the URI does not prove which one.
    Unknown,
}

/// What a label describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LabelSubject {
    /// The tool that was called.
    Tool,
    /// What came back.
    Answer,
}

/// One label and where it came from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LabelRecord {
    pub about: LabelSubject,
    /// The tool id, resource URI or prompt the label was on.
    pub on: String,
    pub scheme: String,
    pub value: Value,
    pub source: LabelSource,
    /// How often the run met this same label.
    #[serde(default)]
    pub times: u64,
}

/// What a run touched, for the final answer.
#[derive(Debug, Clone, PartialEq)]
pub struct LabelReport {
    /// Combined answer labels, as the `schemes` object of [`DATA_LABELS_KEY`].
    pub schemes: Map<String, Value>,
    pub records: Vec<LabelRecord>,
    /// Labels left out of `records` because there were too many or one was too
    /// large. They still count in `schemes`.
    pub omitted: u64,
}

#[derive(Debug, Default)]
struct State {
    records: Vec<LabelRecord>,
    record_bytes: usize,
    omitted: u64,
    combined: Combined,
    /// Calls the person refused in this run.
    refused: Vec<Value>,
    /// What the person agreed to, by the key of its question, until the call is
    /// repeated after a sign-in.
    agreed: HashMap<String, [u8; 32]>,
}

/// Collects labels while a run is going. Clones share one collection.
#[derive(Debug, Clone, Default)]
pub struct RunLabels {
    state: Arc<Mutex<State>>,
    /// Where to ask the person when their app cannot.
    page: Option<Arc<dyn ApprovalPage>>,
}

impl RunLabels {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[must_use]
    pub fn with_page(mut self, page: Arc<dyn ApprovalPage>) -> Self {
        self.page = Some(page);
        self
    }

    #[must_use]
    pub fn page(&self) -> Option<&dyn ApprovalPage> {
        self.page.as_deref()
    }

    /// A nested or linked run left OMITTED labels out of its own account.
    pub fn note_omitted(&self, omitted: u64) {
        let mut state = self.lock();
        state.omitted = state.omitted.saturating_add(omitted);
    }

    /// The person refused CALL.
    pub fn refuse(&self, call: &Value) {
        self.lock().refused.push(call.clone());
    }

    /// Whether asking about CALL would repeat a question the person said no to.
    /// After a few refusals that holds for every call: a script must not wear
    /// them down with small changes.
    #[must_use]
    pub fn refused(&self, call: &Value) -> bool {
        let refused = &self.lock().refused;
        refused.len() >= MAX_REFUSALS || refused.contains(call)
    }

    /// The person agreed to CALL when asked under KEY.
    pub fn agree(&self, key: &str, call: [u8; 32]) {
        self.lock().agreed.insert(key.to_owned(), call);
    }

    /// Whether the person agreed to exactly CALL under KEY. It counts once.
    #[must_use]
    pub fn take_agreed(&self, key: &str, call: &[u8; 32]) -> bool {
        self.lock().agreed.remove(key).as_ref() == Some(call)
    }

    /// Take over the account of a nested run of this same Labby, sources
    /// included. Never use it for what a connected server sent.
    pub fn absorb(&self, schemes: &Value, records: &Value, omitted: u64) {
        let records = Vec::<LabelRecord>::deserialize(records).unwrap_or_default();
        let mut state = self.lock();
        state.omitted = state.omitted.saturating_add(omitted);
        for (scheme, value) in schemes.as_object().into_iter().flatten() {
            state.combine(scheme, value);
        }
        for record in records {
            let times = record.times.max(1);
            state.note(
                record.about,
                &record.on,
                &record.scheme,
                record.value,
                record.source,
                times,
            );
        }
    }

    /// Note a label on a tool the run called.
    pub fn note_tool(&self, id: &str, scheme: &str, value: Value, source: LabelSource) {
        self.lock()
            .note(LabelSubject::Tool, id, scheme, value, source, 1);
    }

    /// Note a label on something the run read that the answer itself did not
    /// carry, such as one from Labby's settings.
    pub fn note_answer(&self, on: &str, scheme: &str, value: Value, source: LabelSource) {
        let mut state = self.lock();
        state.combine(scheme, &value);
        state.note(LabelSubject::Answer, on, scheme, value, source, 1);
    }

    /// Note every label on ANSWER, a serialized MCP result, and on its blocks.
    pub fn note_result(&self, on: &str, answer: &Value, source: &LabelSource) {
        let mut found = Found::default();
        found.item(&[answer]);
        for list in ["content", "contents", "messages", "resources", "events"] {
            let blocks = answer.get(list).and_then(Value::as_array);
            let blocks = blocks.map_or(&[][..], Vec::as_slice);
            found.missed += blocks.len().saturating_sub(MAX_BLOCKS) as u64;
            for block in blocks.iter().take(MAX_BLOCKS) {
                // A prompt message holds its block one level down.
                let inner = [block.get("content"), block.get("resource")];
                let levels: Vec<_> = std::iter::once(block)
                    .chain(inner.into_iter().flatten())
                    .collect();
                found.item(&levels);
            }
        }
        let mut state = self.lock();
        state.omitted = state.omitted.saturating_add(found.missed);
        for (scheme, value) in found.labels {
            state.combine(scheme, value);
            state.note(
                LabelSubject::Answer,
                on,
                scheme,
                value.clone(),
                source.clone(),
                1,
            );
        }
    }

    /// What the run has touched so far, or `None` when nothing was labelled.
    #[must_use]
    pub fn report(&self) -> Option<LabelReport> {
        let state = self.lock();
        // What matters most comes first, where a cut reaches last.
        let mut records = state.records.clone();
        records.sort_by_key(|record| !record.kept());
        let report = LabelReport {
            schemes: state.combined.schemes(),
            records,
            omitted: state.omitted,
        };
        (!report.records.is_empty() || report.omitted > 0).then_some(report)
    }
}

impl LabelRecord {
    /// Whether the record may use the room that servers' other labels cannot.
    fn kept(&self) -> bool {
        matches!(self.source, LabelSource::Labby | LabelSource::Settings)
            || (self.about == LabelSubject::Tool && says_impossible(&self.scheme, &self.value))
    }

    fn bytes(&self) -> usize {
        serde_json::to_vec(self).map_or(usize::MAX, |json| json.len())
    }
}

impl State {
    fn combine(&mut self, scheme: &str, value: &Value) {
        let dropped = self.combined.add(scheme, value);
        self.omitted = self.omitted.saturating_add(dropped);
    }

    fn note(
        &mut self,
        about: LabelSubject,
        on: &str,
        scheme: &str,
        value: Value,
        source: LabelSource,
        times: u64,
    ) {
        let on: String = on.chars().take(MAX_ON_CHARS).collect();
        if let Some(known) = self.records.iter_mut().find(|known| {
            known.about == about
                && known.on == on
                && known.scheme == scheme
                && known.value == value
                && known.source == source
        }) {
            known.times = known.times.saturating_add(times);
            return;
        }
        let record = LabelRecord {
            about,
            on,
            scheme: scheme.to_owned(),
            value,
            source,
            times,
        };
        if !fits(&record.value) || !self.has_room(&record) {
            self.omitted = self.omitted.saturating_add(1);
            return;
        }
        self.record_bytes += record.bytes();
        self.records.push(record);
    }

    fn has_room(&self, record: &LabelRecord) -> bool {
        let bytes = record.bytes();
        if matches!(record.source, LabelSource::Server(_) | LabelSource::Unknown) {
            let (count, used) = self
                .records
                .iter()
                .filter(|known| known.source == record.source)
                .fold((0, 0), |(count, used), known| {
                    (count + 1, used + known.bytes())
                });
            if count >= MAX_SERVER_RECORDS || used + bytes > MAX_SERVER_BYTES {
                return false;
            }
        }
        let (kept_records, kept_bytes) = if record.kept() {
            (0, 0)
        } else {
            (KEPT_RECORDS, KEPT_BYTES)
        };
        self.records.len() < MAX_RECORDS - kept_records
            && self.record_bytes.saturating_add(bytes) <= MAX_RECORD_BYTES - kept_bytes
    }
}

fn fits(value: &Value) -> bool {
    crate::protocol::serialized_len_within(value, MAX_VALUE_BYTES).is_ok()
}

#[derive(Default)]
struct Found<'a> {
    labels: Vec<(&'a str, &'a Value)>,
    /// Labels or blocks left unread because there were too many.
    missed: u64,
}

impl<'a> Found<'a> {
    /// Collect the labels on one item, given with its inner levels.
    fn item(&mut self, levels: &[&'a Value]) {
        for meta in levels
            .iter()
            .filter_map(|level| level.get("_meta").and_then(Value::as_object))
        {
            self.missed += schemes_of(meta, DATA_LABELS_KEY)
                .count()
                .saturating_sub(MAX_SCHEMES) as u64;
            self.labels.extend(envelope_schemes(meta, DATA_LABELS_KEY));
        }
    }
}

/// Answer labels of a run folded into one value per scheme. It only ever says
/// that data needs care. "Public", "internal" and "trusted" are left to the
/// records, each with who claims it: for the whole run they would be Labby's own
/// promise, also about the data that carried no label.
#[derive(Debug, Default)]
struct Combined {
    sensitive: bool,
    untrusted: bool,
    /// Index in [`STRICT_CLASSES`].
    class: Option<usize>,
    regulatory: BTreeSet<String>,
    labels: BTreeSet<String>,
    fides: bool,
}

/// Classes that ask for care, the mildest first.
const STRICT_CLASSES: [&str; 2] = ["confidential", "restricted"];

/// Words that would promise that data needs no care.
const OPEN_WORDS: [&str; 3] = ["public", "internal", "trusted"];

impl Combined {
    /// Take up VALUE, and say how many of its list items had no room.
    fn add(&mut self, scheme: &str, value: &Value) -> u64 {
        let flag = |name: &str| value.get(name).and_then(Value::as_bool) == Some(true);
        let text = |name: &str| value.get(name).and_then(Value::as_str);
        match scheme {
            BASIC_SCHEME => {
                self.sensitive |= flag("sensitive");
                self.untrusted |= flag("untrusted");
            }
            DATA_CLASS_SCHEME => {
                let class = STRICT_CLASSES
                    .iter()
                    .position(|known| Some(*known) == text("class"));
                self.class = self.class.max(class);
                return extend(&mut self.regulatory, value.get("regulatory"))
                    + extend(&mut self.labels, value.get("labels"));
            }
            FIDES_SCHEME => {
                self.fides |= text("integrity") != Some("trusted")
                    || text("confidentiality") != Some("public");
            }
            _ => {}
        }
        0
    }

    fn schemes(&self) -> Map<String, Value> {
        let mut schemes = Map::new();
        let mut basic = Map::new();
        if self.sensitive {
            basic.insert("sensitive".into(), json!(true));
        }
        if self.untrusted {
            basic.insert("untrusted".into(), json!(true));
        }
        if !basic.is_empty() {
            schemes.insert(BASIC_SCHEME.into(), Value::Object(basic));
        }
        let mut class = Map::new();
        if let Some(rank) = self.class {
            class.insert("class".into(), json!(STRICT_CLASSES[rank]));
        }
        if !self.regulatory.is_empty() {
            class.insert("regulatory".into(), json!(self.regulatory));
        }
        if !self.labels.is_empty() {
            class.insert("labels".into(), json!(self.labels));
        }
        if !class.is_empty() {
            schemes.insert(DATA_CLASS_SCHEME.into(), Value::Object(class));
        }
        if self.fides {
            // The scheme has no way to leave one of its two fields open, and it
            // counts what is unknown as private.
            schemes.insert(
                FIDES_SCHEME.into(),
                json!({"integrity": "untrusted", "confidentiality": "private"}),
            );
        }
        schemes
    }
}

/// Add the texts in VALUES, and count those left out.
fn extend(into: &mut BTreeSet<String>, values: Option<&Value>) -> u64 {
    let mut dropped = 0;
    for value in values.and_then(Value::as_array).into_iter().flatten() {
        match value.as_str() {
            Some(known) if into.contains(known) => {}
            // Only the records, which name who claims it, say so.
            Some(open)
                if OPEN_WORDS
                    .iter()
                    .any(|word| open.eq_ignore_ascii_case(word)) => {}
            Some(value)
                if value.len() <= MAX_LIST_ITEM_BYTES
                    && !value.contains(|c: char| c.is_control() || matches!(c, '"' | '\\'))
                    && into.len() < MAX_LIST =>
            {
                into.insert(value.to_owned());
            }
            _ => dropped += 1,
        }
    }
    dropped
}

#[cfg(test)]
#[path = "labels_tests.rs"]
mod tests;
