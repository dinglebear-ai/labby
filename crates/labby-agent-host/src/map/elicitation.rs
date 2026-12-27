//! ACP elicitations, by form or link, as AHP input requests, and AHP answers
//! back as ACP form content.
//!
//! Ported from hydra-ahp's `src/bridge/elicitation.ts` (MIT, Copyright (c)
//! 2026 Sam Magnuson, <https://github.com/smagnuso/hydra-ahp>). Length, range
//! and item-count limits are checked here; `pattern` and `format` are left to
//! the agent, which checks its own schema.

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};

use super::turns::{field, text};

const CUSTOM_SUFFIX: &str = "_custom";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Text,
    Number,
    Integer,
    Boolean,
    SingleSelect,
    MultiSelect,
}

/// One ACP form field and the AHP question it became.
#[derive(Debug, Clone)]
pub(super) struct Field {
    key: String,
    kind: Kind,
    option_ids: Vec<String>,
    /// The sibling text field that carries free-form input for a select.
    custom_key: Option<String>,
    required: bool,
    /// Whether the schema requires the sibling text field itself.
    custom_required: bool,
    limits: Map<String, Value>,
    /// The sibling text field's own length limits.
    custom_limits: Map<String, Value>,
}

/// An input request and the fields its answers fill.
#[derive(Debug, Clone)]
pub(super) struct FormPlan {
    pub(super) request: Value,
    pub(super) fields: Vec<Field>,
}

fn non_empty<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    text(value, key).filter(|value| !value.is_empty())
}

fn options_of(list: &Value) -> Option<Vec<Value>> {
    list.as_array()?
        .iter()
        .map(|entry| {
            let id = non_empty(entry, "const")?;
            let mut option = json!({"id": id, "label": non_empty(entry, "title").unwrap_or(id)});
            if let Some(description) = non_empty(entry, "description") {
                option["description"] = json!(description);
            }
            Some(option)
        })
        .collect()
}

fn string_list(value: &Value) -> Option<Vec<&str>> {
    value.as_array()?.iter().map(Value::as_str).collect()
}

fn string_options(prop: &Value) -> Option<Vec<Value>> {
    if prop.get("oneOf").is_some_and(Value::is_array) {
        return options_of(&prop["oneOf"]);
    }
    let values = string_list(field(prop, "enum"))?;
    let names = field(prop, "enumNames").as_array();
    Some(
        values
            .iter()
            .enumerate()
            .map(|(index, id)| {
                let label = names
                    .and_then(|names| names.get(index))
                    .and_then(Value::as_str)
                    .filter(|name| !name.is_empty())
                    .unwrap_or(id);
                json!({"id": id, "label": label})
            })
            .collect(),
    )
}

fn multi_options(prop: &Value) -> Option<Vec<Value>> {
    let items = field(prop, "items");
    if items.get("anyOf").is_some_and(Value::is_array) {
        return options_of(&items["anyOf"]);
    }
    let values = string_list(field(items, "enum"))?;
    Some(
        values
            .iter()
            .map(|id| json!({"id": id, "label": id}))
            .collect(),
    )
}

fn is_free_text(prop: Option<&Value>) -> bool {
    prop.is_some_and(|prop| text(prop, "type") == Some("string") && string_options(prop).is_none())
}

fn number(prop: &Value, key: &str) -> Option<Value> {
    prop.get(key)
        .filter(|value| value.as_f64().is_some_and(f64::is_finite))
        .cloned()
}

fn option_ids(options: &[Value]) -> Vec<String> {
    options
        .iter()
        .filter_map(|option| text(option, "id").map(str::to_owned))
        .collect()
}

fn recommend(options: Vec<Value>, preset: &[Value]) -> Vec<Value> {
    options
        .into_iter()
        .map(|mut option| {
            if preset.contains(&option["id"]) {
                option["recommended"] = json!(true);
            }
            option
        })
        .collect()
}

/// Turns an `elicitation/create` into an AHP input request, or `None` when AHP
/// has no way to ask it.
pub(super) fn plan(params: &Value, request_id: &str) -> Option<FormPlan> {
    match text(params, "mode") {
        Some("url") => plan_link(params, request_id),
        _ => plan_form(params, request_id),
    }
}

/// A link the person is to open. It asks nothing here, so it has no fields, and
/// only a web address is one to offer.
fn plan_link(params: &Value, request_id: &str) -> Option<FormPlan> {
    let url = text(params, "url")?;
    let scheme = url.split_once("://")?.0.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "https" | "http") {
        return None;
    }
    let mut request = json!({"id": request_id, "url": url});
    if let Some(message) = non_empty(params, "message") {
        request["message"] = json!(message);
    }
    Some(FormPlan {
        request,
        fields: Vec::new(),
    })
}

/// Turns an `elicitation/create` form into an AHP input request, or `None`
/// when AHP has no way to ask it. A form without properties asks for a plain
/// yes or no, so it is its message alone.
pub(super) fn plan_form(params: &Value, request_id: &str) -> Option<FormPlan> {
    if text(params, "mode").is_some_and(|mode| mode != "form") {
        return None;
    }
    let schema = field(params, "requestedSchema");
    let none = Map::new();
    let props = match field(schema, "properties") {
        Value::Null => &none,
        props => props.as_object()?,
    };
    let message = non_empty(params, "message");
    if props.is_empty() {
        let message = message.filter(|message| !message.trim().is_empty())?;
        return Some(FormPlan {
            request: json!({"id": request_id, "message": message}),
            fields: Vec::new(),
        });
    }
    let required: BTreeSet<&str> = field(schema, "required")
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut folded = BTreeSet::new();
    for (key, prop) in props {
        let custom = format!("{key}{CUSTOM_SUFFIX}");
        let selects = if text(prop, "type") == Some("array") {
            multi_options(prop).is_some()
        } else {
            string_options(prop).is_some()
        };
        if selects && is_free_text(props.get(&custom)) {
            folded.insert(custom);
        }
    }
    let standalone: Vec<&String> = props.keys().filter(|key| !folded.contains(*key)).collect();
    let mut questions = Vec::new();
    let mut fields = Vec::new();
    for key in &standalone {
        let prop = &props[*key];
        let custom = format!("{key}{CUSTOM_SUFFIX}");
        let custom_key = folded.contains(&custom).then_some(custom);
        let key_required = required.contains(key.as_str());
        let custom_required = custom_key
            .as_deref()
            .is_some_and(|custom| required.contains(custom));
        let is_required = key_required || custom_required;
        let title = non_empty(prop, "title");
        let prompt = non_empty(prop, "description")
            .or(if standalone.len() == 1 { message } else { None })
            .or(title)
            .unwrap_or(key);
        let mut base = json!({"id": key, "message": prompt});
        if let Some(title) = title {
            base["title"] = json!(title);
        }
        if is_required {
            base["required"] = json!(true);
        }
        let custom_limits: Map<String, Value> = custom_key
            .as_ref()
            .and_then(|custom| props.get(custom))
            .map(|prop| {
                ["minLength", "maxLength"]
                    .into_iter()
                    .filter_map(|name| number(prop, name).map(|value| (name.to_owned(), value)))
                    .collect()
            })
            .unwrap_or_default();
        let mut limits = Map::new();
        for name in [
            "minLength",
            "maxLength",
            "minimum",
            "maximum",
            "minItems",
            "maxItems",
        ] {
            if let Some(value) = number(prop, name) {
                limits.insert(name.to_owned(), value);
            }
        }
        let make = |kind: Kind, option_ids: Vec<String>| Field {
            key: (*key).clone(),
            kind,
            option_ids,
            custom_key: custom_key.clone(),
            required: key_required,
            custom_required,
            limits: limits.clone(),
            custom_limits: custom_limits.clone(),
        };
        let mut question = base;
        match text(prop, "type") {
            Some("array") => {
                let options = multi_options(prop)?;
                let preset = field(prop, "default")
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                fields.push(make(Kind::MultiSelect, option_ids(&options)));
                question["kind"] = json!("multi-select");
                question["options"] = json!(recommend(options, &preset));
                question["allowFreeformInput"] = json!(custom_key.is_some());
                if let Some(min) = number(prop, "minItems") {
                    question["min"] = min;
                }
                if let Some(max) = number(prop, "maxItems") {
                    question["max"] = max;
                }
            }
            Some("string") => {
                if let Some(options) = string_options(prop) {
                    let preset: Vec<Value> = prop.get("default").cloned().into_iter().collect();
                    fields.push(make(Kind::SingleSelect, option_ids(&options)));
                    question["kind"] = json!("single-select");
                    question["options"] = json!(recommend(options, &preset));
                    question["allowFreeformInput"] = json!(custom_key.is_some());
                } else {
                    fields.push(make(Kind::Text, Vec::new()));
                    question["kind"] = json!("text");
                    if let Some(format) = non_empty(prop, "format") {
                        question["format"] = json!(format);
                    }
                    if let Some(min) = number(prop, "minLength") {
                        question["min"] = min;
                    }
                    if let Some(max) = number(prop, "maxLength") {
                        question["max"] = max;
                    }
                    if let Some(default) = text(prop, "default") {
                        question["defaultValue"] = json!(default);
                    }
                }
            }
            Some(kind @ ("number" | "integer")) => {
                fields.push(make(
                    if kind == "number" {
                        Kind::Number
                    } else {
                        Kind::Integer
                    },
                    Vec::new(),
                ));
                question["kind"] = json!(kind);
                if let Some(min) = number(prop, "minimum") {
                    question["min"] = min;
                }
                if let Some(max) = number(prop, "maximum") {
                    question["max"] = max;
                }
                if let Some(default) = number(prop, "default") {
                    question["defaultValue"] = default;
                }
            }
            Some("boolean") => {
                fields.push(make(Kind::Boolean, Vec::new()));
                question["kind"] = json!("boolean");
                if let Some(default) = prop.get("default").filter(|value| value.is_boolean()) {
                    question["defaultValue"] = default.clone();
                }
            }
            _ => return None,
        }
        questions.push(question);
    }
    // The one question of a form can say the message itself.
    let is_asked = |message: &&str| matches!(&questions[..], [only] if only["message"] == *message);
    let message = message.filter(|message| !is_asked(message));
    let mut request = json!({"id": request_id, "questions": questions});
    if let Some(message) = message {
        request["message"] = json!(message);
    }
    Some(FormPlan { request, fields })
}

/// What answers fold into: the form content, or why they cannot.
#[derive(Debug, PartialEq)]
pub(super) enum Folded {
    Content(Map<String, Value>),
    /// A required field left unanswered.
    Missing(String),
    /// An answer outside the field's limits.
    Invalid(String),
}

/// Folds AHP answers back into the ACP form content.
pub(super) fn content_from(fields: &[Field], answers: &Map<String, Value>) -> Folded {
    let mut content = Map::new();
    for field_spec in fields {
        let answer = answers.get(&field_spec.key).unwrap_or(&Value::Null);
        let answered = matches!(text(answer, "state"), Some("draft" | "submitted"))
            .then(|| field(answer, "value"));
        let freeform: Vec<&str> = answered
            .and_then(|value| value.get("freeformValues"))
            .or_else(|| answer.get("freeformValues"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|entry| !entry.is_empty())
            .collect();
        if let Some(value) = answered.map(|answered| field(answered, "value")) {
            let picked = match field_spec.kind {
                Kind::MultiSelect => value.as_array().map(|values| {
                    // An empty selection that was submitted is an answer;
                    // `minItems` decides whether it is enough.
                    Value::Array(
                        values
                            .iter()
                            .filter(|entry| {
                                entry.as_str().is_some_and(|entry| {
                                    field_spec.option_ids.iter().any(|id| id == entry)
                                })
                            })
                            .cloned()
                            .collect(),
                    )
                }),
                Kind::SingleSelect => value
                    .as_str()
                    .filter(|value| field_spec.option_ids.iter().any(|id| id == value))
                    .map(|value| json!(value)),
                Kind::Text => value.is_string().then(|| value.clone()),
                Kind::Number => value.is_number().then(|| value.clone()),
                // AHP carries every number as a float; a whole one goes back as an integer.
                #[allow(clippy::cast_possible_truncation)]
                Kind::Integer => value.as_f64().map(|number| {
                    if number.fract() == 0.0 && number.abs() < 9.0e15 {
                        json!(number as i64)
                    } else {
                        json!(number)
                    }
                }),
                Kind::Boolean => value.is_boolean().then(|| value.clone()),
            };
            if let Some(picked) = picked {
                content.insert(field_spec.key.clone(), picked);
            }
        }
        if let Some(custom) = &field_spec.custom_key
            && !freeform.is_empty()
        {
            content.insert(custom.clone(), json!(freeform.join(", ")));
        }
        // Each property keeps the requiredness its schema gave it.
        if field_spec.required && !content.contains_key(&field_spec.key) {
            return Folded::Missing(field_spec.key.clone());
        }
        if let Some(custom) = &field_spec.custom_key
            && field_spec.custom_required
            && !content.contains_key(custom)
        {
            return Folded::Missing(custom.clone());
        }
    }
    for field_spec in fields {
        if let Some(problem) = content
            .get(&field_spec.key)
            .and_then(|value| violation(field_spec, value))
        {
            return Folded::Invalid(format!("{} {problem}", field_spec.key));
        }
        if let Some(custom) = &field_spec.custom_key
            && let Some(problem) = content
                .get(custom)
                .and_then(Value::as_str)
                .and_then(|value| length_violation(&field_spec.custom_limits, value))
        {
            return Folded::Invalid(format!("{custom} {problem}"));
        }
    }
    Folded::Content(content)
}

fn limit(field_spec: &Field, name: &str) -> Option<f64> {
    field_spec.limits.get(name).and_then(Value::as_f64)
}

#[allow(clippy::cast_precision_loss)]
fn length_violation(limits: &Map<String, Value>, value: &str) -> Option<String> {
    let length = value.chars().count() as f64;
    let bound = |name: &str| limits.get(name).and_then(Value::as_f64);
    if let Some(min) = bound("minLength").filter(|min| length < *min) {
        return Some(format!("needs at least {min} characters"));
    }
    if let Some(max) = bound("maxLength").filter(|max| length > *max) {
        return Some(format!("allows at most {max} characters"));
    }
    None
}

#[allow(clippy::cast_precision_loss)]
fn violation(field_spec: &Field, value: &Value) -> Option<String> {
    if let (Kind::Text, Some(value)) = (field_spec.kind, value.as_str()) {
        return length_violation(&field_spec.limits, value);
    }
    if let Some(number) = value.as_f64() {
        if field_spec.kind == Kind::Integer && number.fract() != 0.0 {
            return Some("must be a whole number".to_owned());
        }
        if let Some(min) = limit(field_spec, "minimum").filter(|min| number < *min) {
            return Some(format!("must be at least {min}"));
        }
        if let Some(max) = limit(field_spec, "maximum").filter(|max| number > *max) {
            return Some(format!("must be at most {max}"));
        }
    }
    if let Some(items) = value.as_array() {
        let count = items.len() as f64;
        if let Some(min) = limit(field_spec, "minItems").filter(|min| count < *min) {
            return Some(format!("needs at least {min} selections"));
        }
        if let Some(max) = limit(field_spec, "maxItems").filter(|max| count > *max) {
            return Some(format!("allows at most {max} selections"));
        }
    }
    None
}

/// The ACP action for an AHP response kind.
pub(super) fn action_of(response: &Value) -> &'static str {
    match response.as_str() {
        Some("accept") => "accept",
        Some("decline") => "decline",
        _ => "cancel",
    }
}
