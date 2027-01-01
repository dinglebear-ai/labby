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

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::approval::ApprovalPage;

/// Labels on what a request returned: a result or a content block.
pub const DATA_LABELS_KEY: &str = "io.modelcontextprotocol/data-labels";
/// Two yes/no flags: `sensitive` and `untrusted`.
pub const BASIC_SCHEME: &str = "basic.v1";
/// `class` plus regulatory scopes.
pub const DATA_CLASS_SCHEME: &str = "data-class.v1";
/// FIDES information-flow control: `integrity` and `confidentiality`.
pub const FIDES_SCHEME: &str = "ifc.fides.v1";

/// Most distinct labels one run reports.
const MAX_RECORDS: usize = 64;
/// Most schemes read from one envelope.
const MAX_SCHEMES: usize = 16;
/// Most bytes one run's records take together, as JSON.
const MAX_RECORD_BYTES: usize = 8 * 1024;
/// Largest scheme value kept.
const MAX_VALUE_BYTES: usize = 2048;
const MAX_SCHEME_ID_BYTES: usize = 128;
/// Most content blocks scanned for labels of their own.
const MAX_BLOCKS: usize = 1024;
/// Most values kept in one combined list.
const MAX_LIST: usize = 16;
const MAX_LIST_ITEM_BYTES: usize = 64;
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
}

/// Collects labels while a run is going. Clones share one collection.
#[derive(Debug, Clone, Default)]
pub struct RunLabels {
    state: Arc<Mutex<State>>,
    /// Whether the call this handle was made for noted its answer.
    noted: Arc<AtomicBool>,
    /// Where to ask the person when their app cannot.
    page: Option<Arc<dyn ApprovalPage>>,
}

impl RunLabels {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A handle for one call, which shares the collection. After the call,
    /// [`Self::settle`] tells whether anyone looked at its answer.
    #[must_use]
    pub fn for_call(&self) -> Self {
        Self {
            state: Arc::clone(&self.state),
            noted: Arc::default(),
            page: self.page.clone(),
        }
    }

    pub(crate) fn set_page(&mut self, page: Arc<dyn ApprovalPage>) {
        self.page = Some(page);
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

    /// The call of this handle answered. Data that nobody looked at for labels
    /// counts as unlabelled.
    pub fn settle(&self) {
        if !self.noted.load(Ordering::Acquire) {
            self.note_unlabelled();
        }
    }

    /// The run read data that carries no labels, so nothing may call the whole
    /// run public or trusted.
    pub fn note_unlabelled(&self) {
        let combined = &mut self.lock().combined;
        combined.fides_gap = true;
        combined.class_gap = true;
    }

    /// Take over the account of a nested run of this same Labby, sources
    /// included. Never use it for what a connected server sent.
    pub fn absorb(&self, schemes: &Value, records: &Value, omitted: u64) {
        self.noted.store(true, Ordering::Release);
        let records = Vec::<LabelRecord>::deserialize(records).unwrap_or_default();
        let mut state = self.lock();
        state.omitted = state.omitted.saturating_add(omitted);
        for (scheme, value) in schemes.as_object().into_iter().flatten() {
            state.combined.add(scheme, value);
        }
        state.combined.gaps(|known| schemes.get(known).is_some());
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
        state.combined.add(scheme, &value);
        state.note(LabelSubject::Answer, on, scheme, value, source, 1);
    }

    /// Note every label on ANSWER, a serialized MCP result, and on its blocks.
    pub fn note_result(&self, on: &str, answer: &Value, source: &LabelSource) {
        self.noted.store(true, Ordering::Release);
        let mut found = Found::default();
        let whole = found.item(&[answer]);
        let mut parts = Vec::new();
        for list in ["content", "contents", "messages"] {
            let blocks = answer.get(list).and_then(Value::as_array);
            let blocks = blocks.map_or(&[][..], Vec::as_slice);
            found.missed += blocks.len().saturating_sub(MAX_BLOCKS) as u64;
            for block in blocks.iter().take(MAX_BLOCKS) {
                // A prompt message holds its block one level down.
                let inner = [block.get("content"), block.get("resource")];
                let levels: Vec<_> = std::iter::once(block)
                    .chain(inner.into_iter().flatten())
                    .collect();
                parts.push(found.item(&levels));
            }
        }
        let missed = found.missed;
        let labels = found.labels;
        let mut state = self.lock();
        state.omitted = state.omitted.saturating_add(missed);
        // A label on the result covers its blocks. Without one, each block
        // needs its own.
        state.combined.gaps(|scheme| {
            missed == 0
                && (whole.contains(scheme)
                    || (!parts.is_empty() && parts.iter().all(|part| part.contains(scheme))))
        });
        for (scheme, value) in labels {
            state.combined.add(scheme, value);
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
        let report = LabelReport {
            schemes: state.combined.schemes(),
            records: state.records.clone(),
            omitted: state.omitted,
        };
        (!report.records.is_empty() || report.omitted > 0).then_some(report)
    }
}

impl State {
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
        if self.records.len() >= MAX_RECORDS || !fits(&value) {
            self.omitted = self.omitted.saturating_add(1);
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
        let bytes = serde_json::to_vec(&record).map_or(usize::MAX, |json| json.len());
        if self.record_bytes.saturating_add(bytes) > MAX_RECORD_BYTES {
            self.omitted = self.omitted.saturating_add(1);
            return;
        }
        self.record_bytes += bytes;
        self.records.push(record);
    }
}

fn fits(value: &Value) -> bool {
    crate::protocol::serialized_len_within(value, MAX_VALUE_BYTES).is_ok()
}

/// Whether ID is a scheme identifier the specification allows.
#[must_use]
pub fn is_scheme_id(id: &str) -> bool {
    id.len() <= MAX_SCHEME_ID_BYTES
        && id.starts_with(|first: char| first.is_ascii_alphanumeric())
        && id
            .chars()
            .all(|char| char.is_ascii_alphanumeric() || matches!(char, '.' | '_' | '-' | '/'))
}

fn schemes_of<'a>(
    meta: &'a Map<String, Value>,
    key: &str,
) -> impl Iterator<Item = (&'a str, &'a Value)> {
    meta.get(key)
        .and_then(|envelope| envelope.get("schemes"))
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(id, _)| is_scheme_id(id))
        .map(|(id, value)| (id.as_str(), value))
}

/// The `schemes` of the KEY envelope in META, skipping malformed names. Those
/// this module combines come first, so padding cannot push them out.
pub fn envelope_schemes<'a>(
    meta: &'a Map<String, Value>,
    key: &str,
) -> impl Iterator<Item = (&'a str, &'a Value)> {
    let known = |scheme: &str| [BASIC_SCHEME, DATA_CLASS_SCHEME, FIDES_SCHEME].contains(&scheme);
    schemes_of(meta, key)
        .filter(move |(scheme, _)| known(scheme))
        .chain(schemes_of(meta, key).filter(move |(scheme, _)| !known(scheme)))
        .take(MAX_SCHEMES)
}

#[derive(Default)]
struct Found<'a> {
    labels: Vec<(&'a str, &'a Value)>,
    /// Labels or blocks left unread because there were too many.
    missed: u64,
}

impl<'a> Found<'a> {
    /// Collect the labels on one item, given with its inner levels, and say
    /// which schemes it carries.
    fn item(&mut self, levels: &[&'a Value]) -> BTreeSet<&'a str> {
        let mut carries = BTreeSet::new();
        for meta in levels
            .iter()
            .filter_map(|level| level.get("_meta").and_then(Value::as_object))
        {
            self.missed += schemes_of(meta, DATA_LABELS_KEY)
                .count()
                .saturating_sub(MAX_SCHEMES) as u64;
            for (scheme, value) in envelope_schemes(meta, DATA_LABELS_KEY) {
                carries.insert(scheme);
                self.labels.push((scheme, value));
            }
        }
        carries
    }
}

/// Answer labels of a run folded into one value per scheme. Each fold only
/// moves toward the more careful value.
#[derive(Debug, Default)]
struct Combined {
    sensitive: bool,
    untrusted: bool,
    class: Option<usize>,
    regulatory: BTreeSet<String>,
    labels: BTreeSet<String>,
    data_class: bool,
    fides: Option<Fides>,
    /// Some data carried no label of the scheme, or none this module can rank, so no lenient value holds for
    /// the whole run.
    fides_gap: bool,
    class_gap: bool,
}

#[derive(Debug, Clone, Copy)]
struct Fides {
    trusted: bool,
    public: bool,
}

const CLASSES: [&str; 4] = ["public", "internal", "confidential", "restricted"];
const CONFIDENTIAL: usize = 2;

impl Combined {
    /// Note which schemes one piece of data did not carry.
    fn gaps(&mut self, carries: impl Fn(&str) -> bool) {
        self.fides_gap |= !carries(FIDES_SCHEME);
        self.class_gap |= !carries(DATA_CLASS_SCHEME);
    }

    fn add(&mut self, scheme: &str, value: &Value) {
        let flag = |name: &str| value.get(name).and_then(Value::as_bool) == Some(true);
        let text = |name: &str| value.get(name).and_then(Value::as_str);
        match scheme {
            BASIC_SCHEME => {
                self.sensitive |= flag("sensitive");
                self.untrusted |= flag("untrusted");
            }
            DATA_CLASS_SCHEME => {
                self.data_class = true;
                if let Some(class) = text("class") {
                    match CLASSES.iter().position(|known| *known == class) {
                        Some(rank) => self.class = self.class.max(Some(rank)),
                        None => self.class_gap = true,
                    }
                } else {
                    self.class_gap = true;
                }
                extend(&mut self.regulatory, value.get("regulatory"));
                extend(&mut self.labels, value.get("labels"));
            }
            FIDES_SCHEME => {
                let seen = self.fides.get_or_insert(Fides {
                    trusted: true,
                    public: true,
                });
                seen.trusted &= text("integrity") == Some("trusted");
                seen.public &= text("confidentiality") == Some("public");
            }
            _ => {}
        }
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
        if self.data_class {
            let mut class = Map::new();
            // Beside unlabelled data, a low class would be a promise about it.
            let floor = if self.class_gap { CONFIDENTIAL } else { 0 };
            if let Some(rank) = self.class.filter(|rank| *rank >= floor) {
                class.insert("class".into(), json!(CLASSES[rank]));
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
        }
        if let Some(seen) = self.fides {
            let trusted = seen.trusted && !self.fides_gap;
            let public = seen.public && !self.fides_gap;
            schemes.insert(
                FIDES_SCHEME.into(),
                json!({
                    "integrity": if trusted { "trusted" } else { "untrusted" },
                    "confidentiality": if public { "public" } else { "private" },
                }),
            );
        }
        schemes
    }
}

fn extend(into: &mut BTreeSet<String>, values: Option<&Value>) {
    for value in values.and_then(Value::as_array).into_iter().flatten() {
        if let Some(value) = value.as_str()
            && value.len() <= MAX_LIST_ITEM_BYTES
            && !value.contains(|c: char| c.is_control() || matches!(c, '"' | '\\'))
            && into.len() < MAX_LIST
        {
            into.insert(value.to_owned());
        }
    }
}

#[cfg(test)]
#[path = "labels_tests.rs"]
mod tests;
