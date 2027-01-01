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
use std::sync::{Arc, Mutex, PoisonError};

use serde::Serialize;
use serde_json::{Map, Value, json};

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
const MAX_LIST: usize = 64;

/// Who says so.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "from", content = "name", rename_all = "snake_case")]
pub enum LabelSource {
    /// A connected server's own claim. Labby has not checked it.
    Server(String),
    /// Labby, about its own tools and data.
    Labby,
    /// The person who runs Labby, in its settings.
    Settings,
}

/// What a label describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LabelSubject {
    /// The tool that was called.
    Tool,
    /// What came back.
    Answer,
}

/// One label and where it came from.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LabelRecord {
    pub about: LabelSubject,
    /// The tool id, resource URI or prompt the label was on.
    pub on: String,
    pub scheme: String,
    pub value: Value,
    pub source: LabelSource,
    /// How often the run met this same label.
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
}

impl RunLabels {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Note a label on a tool the run called.
    pub fn note_tool(&self, id: &str, scheme: &str, value: Value, source: LabelSource) {
        self.lock()
            .note(LabelSubject::Tool, id, scheme, value, source);
    }

    /// Note a label on something the run read that the answer itself did not
    /// carry, such as one from Labby's settings.
    pub fn note_answer(&self, on: &str, scheme: &str, value: Value, source: LabelSource) {
        let mut state = self.lock();
        state.combined.add(scheme, &value);
        state.note(LabelSubject::Answer, on, scheme, value, source);
    }

    /// Note every label on ANSWER, a serialized MCP result, and on its blocks.
    pub fn note_result(&self, on: &str, answer: &Value, source: &LabelSource) {
        let mut labels = Vec::new();
        collect(answer, &mut labels);
        for list in ["content", "contents", "messages"] {
            for block in answer
                .get(list)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .take(MAX_BLOCKS)
            {
                collect(block, &mut labels);
                // A prompt message holds its block one level down.
                if let Some(content) = block.get("content") {
                    collect(content, &mut labels);
                }
                if let Some(resource) = block.get("resource") {
                    collect(resource, &mut labels);
                }
            }
        }
        let mut state = self.lock();
        state.combined.answer(&labels);
        for (scheme, value) in labels {
            state.combined.add(scheme, value);
            state.note(
                LabelSubject::Answer,
                on,
                scheme,
                value.clone(),
                source.clone(),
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
    ) {
        if let Some(known) = self.records.iter_mut().find(|known| {
            known.about == about
                && known.on == on
                && known.scheme == scheme
                && known.value == value
                && known.source == source
        }) {
            known.times += 1;
            return;
        }
        if self.records.len() >= MAX_RECORDS || !fits(&value) {
            self.omitted += 1;
            return;
        }
        let record = LabelRecord {
            about,
            on: on.to_owned(),
            scheme: scheme.to_owned(),
            value,
            source,
            times: 1,
        };
        let bytes = serde_json::to_vec(&record).map_or(usize::MAX, |json| json.len());
        if self.record_bytes.saturating_add(bytes) > MAX_RECORD_BYTES {
            self.omitted += 1;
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

/// The `schemes` of the KEY envelope in META, skipping malformed names.
pub fn envelope_schemes<'a>(
    meta: &'a Map<String, Value>,
    key: &str,
) -> impl Iterator<Item = (&'a str, &'a Value)> {
    meta.get(key)
        .and_then(|envelope| envelope.get("schemes"))
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(id, _)| is_scheme_id(id))
        .take(MAX_SCHEMES)
        .map(|(id, value)| (id.as_str(), value))
}

fn collect<'a>(item: &'a Value, labels: &mut Vec<(&'a str, &'a Value)>) {
    if let Some(meta) = item.get("_meta").and_then(Value::as_object) {
        labels.extend(envelope_schemes(meta, DATA_LABELS_KEY));
    }
}

/// Answer labels of a run folded into one value per scheme. Each fold only
/// moves toward the more careful value.
#[derive(Debug, Default)]
struct Combined {
    sensitive: bool,
    untrusted: bool,
    class: Option<usize>,
    /// A class this module cannot rank, so no combined class is stated.
    unknown_class: bool,
    regulatory: BTreeSet<String>,
    labels: BTreeSet<String>,
    data_class: bool,
    fides: Option<Fides>,
    /// Some answer carried no FIDES label, so the run is of mixed origin.
    unlabelled: bool,
}

#[derive(Debug, Clone, Copy)]
struct Fides {
    trusted: bool,
    public: bool,
}

const CLASSES: [&str; 4] = ["public", "internal", "confidential", "restricted"];

impl Combined {
    fn answer(&mut self, labels: &[(&str, &Value)]) {
        self.unlabelled |= !labels.iter().any(|(scheme, _)| *scheme == FIDES_SCHEME);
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
                        None => self.unknown_class = true,
                    }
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
            if let Some(rank) = self.class.filter(|_| !self.unknown_class) {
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
            let trusted = seen.trusted && !self.unlabelled;
            let public = seen.public && !self.unlabelled;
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
            && value.len() <= MAX_SCHEME_ID_BYTES
            && into.len() < MAX_LIST
        {
            into.insert(value.to_owned());
        }
    }
}

#[cfg(test)]
#[path = "labels_tests.rs"]
mod tests;
