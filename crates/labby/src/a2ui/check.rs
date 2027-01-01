//! Checks A2UI 1.0 messages before anyone sees them.
//!
//! A message must fit the protocol's own schema, each component its catalog's,
//! each function call its function's, and the components must form a tree that
//! starts at `root`. The published schemas leave the last three to code.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use jsonschema::Validator;
use jsonschema::error::ValidationErrorKind;
use labby_gateway::upstream::pool::a2ui::A2UI_VERSION;
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::catalogs::{Catalog, Catalogs};

const COMMON_TYPES: &str = "https://a2ui.org/specification/v1_0/common_types.json";
/// A catalog's own references are relative to this, whatever `$id` it has: that
/// of labby-desktop's is a URN, to which nothing can be relative.
const CATALOG: &str = "https://a2ui.org/specification/v1_0/catalog.json";
/// Most findings of one check.
const MAX_FINDINGS: usize = 50;
/// Longest text of one finding: a schema error can quote the whole value.
const MAX_FINDING_CHARS: usize = 300;
/// How deep a schema is followed beside one value, so a schema that refers to
/// itself ends.
const MAX_SCHEMA_DEPTH: usize = 64;
/// The keys that every component has, whatever its catalog says.
const COMMON_KEYS: [&str; 4] = ["id", "@catalogId", "@accessibility", "@metadata"];
const MESSAGES: [(&str, &str); 6] = [
    ("createSurface", "CreateSurfaceMessage"),
    ("updateComponents", "UpdateComponentsMessage"),
    ("updateDataModel", "UpdateDataModelMessage"),
    ("deleteSurface", "DeleteSurfaceMessage"),
    ("callRendererFunction", "CallRendererFunctionMessage"),
    ("agentFunctionResponse", "AgentFunctionResponseMessage"),
];

static COMMON: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("v1_0/common_types.json")).expect("the schema is JSON")
});

/// A validator for `schema`, which may use the protocol's common types and
/// nothing else from outside: nothing is ever fetched.
fn compile(schema: &Value) -> Result<Validator, String> {
    jsonschema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .with_resource(
            COMMON_TYPES,
            jsonschema::Resource::from_contents(COMMON.clone()),
        )
        .build(schema)
        .map_err(|error| clip(&error.to_string()))
}

/// One validator for each kind of message. Components are left to their
/// catalog, whose errors name the component.
static MESSAGE_SCHEMAS: LazyLock<HashMap<&'static str, Validator>> = LazyLock::new(|| {
    let mut schema: Value = serde_json::from_str(include_str!("v1_0/agent_to_renderer.json"))
        .expect("the schema is JSON");
    schema["$defs"]["Component"] = json!({ "type": "object" });
    let schema = schema.as_object_mut().expect("the schema is an object");
    schema.remove("oneOf");
    MESSAGES
        .iter()
        .map(|(key, definition)| {
            let mut one = schema.clone();
            one.insert("$ref".to_owned(), json!(format!("#/$defs/{definition}")));
            let validator = compile(&Value::Object(one)).expect("the published schema compiles");
            (*key, validator)
        })
        .collect()
});

static COMMON_PART: LazyLock<Validator> = LazyLock::new(|| {
    compile(&json!({
        "$ref": format!("{COMMON_TYPES}#/$defs/ComponentCommon"),
        "unevaluatedProperties": false,
    }))
    .expect("the published schema compiles")
});

/// The schemas of one catalog, compiled when first needed.
pub(super) struct CatalogSchemas {
    /// The catalog with references that resolve from anywhere.
    document: Map<String, Value>,
    compiled: Mutex<BTreeMap<String, Arc<Validator>>>,
}

impl CatalogSchemas {
    pub(super) fn new(catalog: &Value) -> Result<Self, String> {
        let mut document = catalog.clone();
        anchor_references(&mut document)?;
        let Value::Object(mut document) = document else {
            return Err("is not an object".to_owned());
        };
        document.insert("$id".to_owned(), json!(CATALOG));
        // Texts that are no schema, and only cost time to copy.
        for key in ["title", "description", "instructions", "metadata"] {
            document.remove(key);
        }
        Ok(Self {
            document,
            compiled: Mutex::default(),
        })
    }

    /// The validator of one component or function, without unknown properties.
    fn validator(&self, section: &str, name: &str) -> Result<Arc<Validator>, String> {
        let pointer = format!("/{section}/{}", escape(name));
        let compiled = || self.compiled.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(known) = compiled().get(&pointer) {
            return Ok(Arc::clone(known));
        }
        let mut schema = self.document.clone();
        schema.insert(
            "allOf".to_owned(),
            json!([{ "$ref": format!("#{pointer}") }]),
        );
        schema.insert("unevaluatedProperties".to_owned(), json!(false));
        let validator = Arc::new(compile(&Value::Object(schema))?);
        compiled().insert(pointer, Arc::clone(&validator));
        Ok(validator)
    }

    fn definition(&self, section: &str, name: &str) -> Option<&Value> {
        self.document.get(section)?.get(name)
    }

    /// The schema that a reference inside this catalog stands for.
    fn resolve(&self, reference: &str) -> Option<&Value> {
        let pointer = reference.strip_prefix("#/")?;
        let mut parts = pointer.split('/').map(unescape);
        let mut found = self.document.get(&parts.next()?)?;
        for part in parts {
            found = match found {
                Value::Object(entries) => entries.get(&part)?,
                Value::Array(entries) => entries.get(part.parse::<usize>().ok()?)?,
                _ => return None,
            };
        }
        Some(found)
    }
}

/// Make each `$ref` of a catalog absolute or local. One that leads anywhere but
/// the catalog and the common types is an error.
fn anchor_references(schema: &mut Value) -> Result<(), String> {
    match schema {
        Value::Object(entries) => {
            if let Some(Value::String(reference)) = entries.get_mut("$ref") {
                let (document, fragment) = reference
                    .split_once('#')
                    .ok_or_else(|| format!("refers to `{reference}`"))?;
                *reference = match document.rsplit('/').next() {
                    Some("") if document.is_empty() => format!("#{fragment}"),
                    Some("catalog.json") => format!("#{fragment}"),
                    Some("common_types.json") => format!("{COMMON_TYPES}#{fragment}"),
                    _ => return Err(format!("refers to `{reference}`, outside the catalog")),
                };
            }
            entries.values_mut().try_for_each(anchor_references)
        }
        Value::Array(entries) => entries.iter_mut().try_for_each(anchor_references),
        _ => Ok(()),
    }
}

fn escape(name: &str) -> String {
    name.replace('~', "~0").replace('/', "~1")
}

fn unescape(part: &str) -> String {
    part.replace("~1", "/").replace("~0", "~")
}

fn clip(text: &str) -> String {
    match text.char_indices().nth(MAX_FINDING_CHARS) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// One thing that is wrong, or worth knowing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Finding {
    /// Where, as a JSON pointer into the checked list.
    pub(crate) at: String,
    /// The component it is about.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) component: Option<String>,
    pub(crate) what: String,
}

/// What a check found.
#[derive(Debug, Default, Serialize)]
pub(crate) struct Report {
    /// Whether an A2UI client can draw the messages.
    pub(crate) ok: bool,
    /// The surfaces that are there in the end.
    pub(crate) surfaces: Vec<String>,
    /// Every catalog that a client needs for them.
    pub(crate) catalogs: Vec<String>,
    pub(crate) problems: Vec<Finding>,
    /// What draws, but may not be meant.
    pub(crate) notes: Vec<Finding>,
    /// Whether there were more problems or notes than are listed.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) more: bool,
}

/// A component, its place in the list, and the components it holds.
struct Placed {
    at: String,
    kind: String,
    catalog: Option<Arc<Catalog>>,
    children: Vec<String>,
}

#[derive(Default)]
struct Surface {
    at: String,
    catalog: Option<String>,
    components: BTreeMap<String, Placed>,
}

/// Who runs a function call.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Caller {
    /// The server, with a message.
    Agent,
    /// The client, while it draws.
    Drawing,
    /// The client, because a person used the surface.
    Person,
}

struct Check<'a> {
    catalogs: &'a Catalogs,
    report: Report,
    used: BTreeSet<String>,
    surfaces: BTreeMap<String, Surface>,
}

/// Check a whole list of messages, in order, as a client gets them.
pub(crate) fn check(messages: &[Value], catalogs: &Catalogs) -> Report {
    let mut check = Check {
        catalogs,
        report: Report::default(),
        used: BTreeSet::new(),
        surfaces: BTreeMap::new(),
    };
    if messages.is_empty() {
        check.problem("", None, "there are no messages");
    }
    for (index, message) in messages.iter().enumerate() {
        check.message(&format!("/{index}"), message);
    }
    for (id, surface) in std::mem::take(&mut check.surfaces) {
        check.tree(&id, &surface);
        check.report.surfaces.push(id);
    }
    check.report.catalogs = check.used.into_iter().collect();
    check.report.ok = check.report.problems.is_empty();
    check.report
}

impl Check<'_> {
    fn problem(&mut self, at: &str, component: Option<&str>, what: impl AsRef<str>) {
        let finding = Finding {
            at: at.to_owned(),
            component: component.map(str::to_owned),
            what: clip(what.as_ref()),
        };
        if self.report.problems.len() < MAX_FINDINGS {
            self.report.problems.push(finding);
        } else {
            self.report.more = true;
        }
    }

    fn note(&mut self, at: &str, component: Option<&str>, what: impl AsRef<str>) {
        let finding = Finding {
            at: at.to_owned(),
            component: component.map(str::to_owned),
            what: clip(what.as_ref()),
        };
        if self.report.notes.len() < MAX_FINDINGS {
            self.report.notes.push(finding);
        } else {
            self.report.more = true;
        }
    }

    /// Hold `value` against `validator`; whether it fits.
    fn fits(
        &mut self,
        validator: &Validator,
        value: &Value,
        at: &str,
        component: Option<&str>,
    ) -> bool {
        let errors: Vec<_> = validator
            .iter_errors(value)
            .take(MAX_FINDINGS + 1)
            .collect();
        for error in &errors {
            // A part that fails for another reason no longer vouches for its
            // properties, so each of them, right or wrong, would be named too.
            let path = error.instance_path().as_str();
            let echo = matches!(
                error.kind(),
                ValidationErrorKind::UnevaluatedProperties { .. }
            ) && errors.iter().any(|other| {
                !matches!(
                    other.kind(),
                    ValidationErrorKind::UnevaluatedProperties { .. }
                ) && other
                    .instance_path()
                    .as_str()
                    .strip_prefix(path)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            });
            if echo {
                continue;
            }
            self.problem(
                &format!("{at}{}", error.instance_path()),
                component,
                error.to_string(),
            );
        }
        errors.is_empty()
    }

    fn message(&mut self, at: &str, message: &Value) {
        let Some(entries) = message.as_object() else {
            return self.problem(at, None, "a message is an object");
        };
        if entries.get("version").and_then(Value::as_str) != Some(A2UI_VERSION) {
            self.problem(
                at,
                None,
                format!("every message says `\"version\": \"{A2UI_VERSION}\"`"),
            );
        }
        let Some((key, _)) = MESSAGES.iter().find(|(key, _)| entries.contains_key(*key)) else {
            let known = MESSAGES.map(|(key, _)| key).join("`, `");
            return self.problem(at, None, format!("a message has one of `{known}`"));
        };
        // The version has its own, plainer message.
        let mut rest = entries.clone();
        rest.insert("version".to_owned(), json!(A2UI_VERSION));
        if !self.fits(&MESSAGE_SCHEMAS[key], &Value::Object(rest), at, None) {
            return;
        }
        let body = &entries[*key];
        let at = format!("{at}/{key}");
        let surface = body.get("surfaceId").and_then(Value::as_str);
        match *key {
            "createSurface" => self.create(&at, surface.unwrap_or_default(), body),
            "deleteSurface" => {
                self.surfaces.remove(surface.unwrap_or_default());
            }
            "agentFunctionResponse" => {}
            _ => {
                if let Some(id) = surface
                    && !self.surfaces.contains_key(id)
                {
                    return self.problem(&at, None, format!("no surface `{id}` was created"));
                }
                if *key == "updateComponents" {
                    self.components(&at, surface.unwrap_or_default(), &body["components"]);
                } else if let Some(call) = body.get("callFunction") {
                    self.calls(
                        call,
                        None,
                        Caller::Agent,
                        &format!("{at}/callFunction"),
                        None,
                    );
                }
            }
        }
    }

    fn create(&mut self, at: &str, id: &str, body: &Value) {
        if self.surfaces.contains_key(id) {
            return self.problem(at, None, format!("the surface `{id}` is there already"));
        }
        let catalog = body
            .get("catalogId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if let Some(catalog) = &catalog {
            self.catalog(catalog, &format!("{at}/catalogId"), None);
        }
        self.surfaces.insert(
            id.to_owned(),
            Surface {
                at: at.to_owned(),
                catalog,
                components: BTreeMap::new(),
            },
        );
        if let Some(components) = body.get("components") {
            self.components(at, id, components);
        }
    }

    /// The catalog with this id, which a client then needs too.
    fn catalog(&mut self, id: &str, at: &str, component: Option<&str>) -> Option<Arc<Catalog>> {
        self.used.insert(id.to_owned());
        let found = self.catalogs.get(id).cloned();
        if found.is_none() {
            let known = self.catalogs.ids().join("`, `");
            self.problem(
                at,
                component,
                format!("Labby has no catalog `{id}`; it has `{known}`"),
            );
        }
        found
    }

    fn components(&mut self, at: &str, surface: &str, components: &Value) {
        let default = self
            .surfaces
            .get(surface)
            .and_then(|surface| surface.catalog.clone());
        let mut here = BTreeSet::new();
        for (index, component) in components.as_array().into_iter().flatten().enumerate() {
            let at = format!("{at}/components/{index}");
            let Some((id, placed)) = self.component(&at, component, default.as_deref()) else {
                continue;
            };
            if !here.insert(id.clone()) {
                self.problem(&at, Some(&id), format!("the id `{id}` is used twice"));
            }
            if let Some(surface) = self.surfaces.get_mut(surface) {
                surface.components.insert(id, placed);
            }
        }
    }

    fn component(
        &mut self,
        at: &str,
        component: &Value,
        default: Option<&str>,
    ) -> Option<(String, Placed)> {
        let entries = component.as_object()?;
        let (common, own): (Map<_, _>, Map<_, _>) = entries
            .clone()
            .into_iter()
            .partition(|(key, _)| COMMON_KEYS.contains(&key.as_str()));
        let id = entries.get("id").and_then(Value::as_str).map(str::to_owned);
        let name = id.as_deref();
        if !self.fits(&COMMON_PART, &Value::Object(common), at, name) {
            // Without an id nothing can refer to it, and the rest may still help.
            id.as_ref()?;
        }
        let kind = entries
            .get("component")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let mut placed = Placed {
            at: at.to_owned(),
            kind: kind.to_owned(),
            catalog: None,
            children: Vec::new(),
        };
        if kind.is_empty() {
            self.problem(at, name, "a component says which one it is in `component`");
            return id.map(|id| (id, placed));
        }
        let own_catalog = entries.get("@catalogId").and_then(Value::as_str);
        let Some(catalog) = own_catalog.or(default) else {
            self.problem(
                at,
                name,
                "neither the surface nor the component names a catalog",
            );
            return id.map(|id| (id, placed));
        };
        // A catalog of the surface that is not there was reported with it.
        placed.catalog = match own_catalog {
            Some(catalog) => self.catalog(catalog, &format!("{at}/@catalogId"), name),
            None => self.catalogs.get(catalog).cloned(),
        };
        let Some(catalog) = placed.catalog.clone() else {
            return id.map(|id| (id, placed));
        };
        if catalog.definition("components", kind).is_none() {
            self.problem(
                &format!("{at}/component"),
                name,
                format!("`{}` has no component `{kind}`", catalog.id),
            );
            return id.map(|id| (id, placed));
        }
        let own = Value::Object(own);
        match catalog.schemas().and_then(|schemas| {
            schemas
                .validator("components", kind)
                .map(|validator| (schemas, validator))
        }) {
            Ok((schemas, validator)) => {
                self.fits(&validator, &own, at, name);
                let mut children = BTreeSet::new();
                if let Some(definition) = schemas.definition("components", kind) {
                    held_components(
                        schemas,
                        definition,
                        &own,
                        0,
                        &mut BTreeSet::new(),
                        &mut children,
                    );
                }
                placed.children = children.into_iter().collect();
            }
            Err(why) => self.problem(
                at,
                name,
                format!(
                    "the schema of `{kind}` in `{}` is broken: {why}",
                    catalog.id
                ),
            ),
        }
        // A function without a catalog is one of the surface's, also in a
        // component of another catalog.
        let functions = default.and_then(|id| self.catalogs.get(id)).cloned();
        self.calls(component, functions.as_ref(), Caller::Drawing, at, name);
        id.map(|id| (id, placed))
    }

    /// Check each function call inside `value` against its catalog.
    fn calls(
        &mut self,
        value: &Value,
        default: Option<&Arc<Catalog>>,
        caller: Caller,
        at: &str,
        component: Option<&str>,
    ) {
        match value {
            Value::Array(entries) => {
                for (index, entry) in entries.iter().enumerate() {
                    self.calls(entry, default, caller, &format!("{at}/{index}"), component);
                }
            }
            Value::Object(entries) => {
                if let Some(function) = entries.get("@call").and_then(Value::as_str)
                    && !function.starts_with('@')
                {
                    self.call(function, entries, default, caller, at, component);
                }
                if component.is_some()
                    && entries
                        .get("event")
                        .is_some_and(|event| event.get("name").is_some())
                {
                    self.note(
                        at,
                        component,
                        "this sends an event to the server that shows the surface, and Labby itself answers none",
                    );
                }
                for (key, entry) in entries {
                    let caller = match caller {
                        Caller::Drawing if key == "functionCall" => Caller::Person,
                        caller => caller,
                    };
                    let at = format!("{at}/{}", escape(key));
                    self.calls(entry, default, caller, &at, component);
                }
            }
            _ => {}
        }
    }

    fn call(
        &mut self,
        function: &str,
        call: &Map<String, Value>,
        default: Option<&Arc<Catalog>>,
        caller: Caller,
        at: &str,
        component: Option<&str>,
    ) {
        let catalog = match call.get("catalogId").and_then(Value::as_str) {
            Some(id) => self.catalog(id, &format!("{at}/catalogId"), component),
            None => default.cloned(),
        };
        let Some(catalog) = catalog else {
            if !call.contains_key("catalogId") {
                self.problem(
                    at,
                    component,
                    format!("`{function}` has no catalog: the call names none, and Labby has none for the surface"),
                );
            }
            return;
        };
        let Some(definition) = catalog.definition("functions", function) else {
            return self.problem(
                at,
                component,
                format!("`{}` has no function `{function}`", catalog.id),
            );
        };
        let callers = definition
            .get("allowedCallers")
            .and_then(Value::as_str)
            .unwrap_or("rendererOnly");
        let refused = match caller {
            Caller::Agent if callers == "rendererOnly" => "only the client can call",
            Caller::Drawing | Caller::Person if callers == "agentOnly" => "only a message can call",
            Caller::Drawing
                if definition.get("requiresUserActivation") == Some(&Value::Bool(true)) =>
            {
                "only an action of the person, in `functionCall`, can call"
            }
            _ => "",
        };
        if !refused.is_empty() {
            self.problem(at, component, format!("{refused} `{function}`"));
        }
        let mut own = call.clone();
        own.remove("catalogId");
        match catalog
            .schemas()
            .and_then(|schemas| schemas.validator("functions", function))
        {
            Ok(validator) => {
                self.fits(&validator, &Value::Object(own), at, component);
            }
            Err(why) => self.problem(
                at,
                component,
                format!(
                    "the schema of `{function}` in `{}` is broken: {why}",
                    catalog.id
                ),
            ),
        }
    }

    /// Check that a surface's components form one tree under `root`.
    fn tree(&mut self, id: &str, surface: &Surface) {
        let Some(root) = surface.components.get("root") else {
            return self.problem(
                &surface.at,
                None,
                format!("the surface `{id}` has no component with the id `root`"),
            );
        };
        self.nesting("Surface", None, "root", root);
        for (name, placed) in &surface.components {
            for child in &placed.children {
                match surface.components.get(child) {
                    Some(held) => {
                        self.nesting(&placed.kind, placed.catalog.as_ref(), child, held);
                    }
                    None => self.problem(
                        &placed.at,
                        Some(name),
                        format!("there is no component `{child}`"),
                    ),
                }
            }
        }
        // Depth first, without recursion: `open` holds the way down to here.
        let mut done = BTreeSet::new();
        let mut open = vec![("root", root.children.iter())];
        let mut way = BTreeSet::from(["root"]);
        while let Some((name, children)) = open.last_mut() {
            let name = *name;
            let Some(child) = children.next() else {
                open.pop();
                way.remove(name);
                done.insert(name);
                continue;
            };
            if way.contains(child.as_str()) {
                let at = &surface.components[name].at;
                self.problem(
                    at,
                    Some(name),
                    format!("`{child}` is inside itself: `{name}` holds it again"),
                );
            } else if !done.contains(child.as_str())
                && let Some(held) = surface.components.get(child)
            {
                way.insert(child);
                open.push((child, held.children.iter()));
            }
        }
        for (name, placed) in &surface.components {
            if !done.contains(name.as_str()) {
                self.note(
                    &placed.at,
                    Some(name),
                    "nothing under `root` holds this component, so it is not drawn",
                );
            }
        }
    }

    /// The catalog's own rules on what goes inside what.
    fn nesting(
        &mut self,
        parent: &str,
        parent_catalog: Option<&Arc<Catalog>>,
        child_id: &str,
        child: &Placed,
    ) {
        let refuses = |catalog: Option<&Arc<Catalog>>, of: &str, rule: &str, other: &str| {
            catalog
                .and_then(|catalog| catalog.definition("components", of)?.get(rule)?.as_array())
                .is_some_and(|allowed| !allowed.iter().any(|name| name == other))
        };
        if refuses(
            child.catalog.as_ref(),
            &child.kind,
            "allowedParents",
            parent,
        ) || refuses(parent_catalog, parent, "allowedChildren", &child.kind)
        {
            self.problem(
                &child.at,
                Some(child_id),
                format!("`{}` cannot be inside `{parent}`", child.kind),
            );
        }
    }
}

/// Collect the ids of the components that `value` refers to, by following its
/// schema: only that says which texts are ids. `seen` holds each pair of both that
/// was followed, by address, so a schema that refers to itself twice does not
/// double the work at every level.
fn held_components(
    catalog: &CatalogSchemas,
    schema: &Value,
    value: &Value,
    depth: usize,
    seen: &mut BTreeSet<(usize, usize)>,
    found: &mut BTreeSet<String>,
) {
    let pair = (
        std::ptr::from_ref(schema).addr(),
        std::ptr::from_ref(value).addr(),
    );
    if depth >= MAX_SCHEMA_DEPTH || !seen.insert(pair) {
        return;
    }
    let Some(schema) = schema.as_object() else {
        return;
    };
    let mut follow = |schema: &Value, value: &Value| {
        held_components(catalog, schema, value, depth + 1, seen, found);
    };
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        match reference.rsplit_once("common_types.json#/$defs/") {
            Some((_, "ComponentId" | "Child" | "ChildList")) => {
                let listed = value.as_array().into_iter().flatten();
                let repeated = value.get("componentId").into_iter();
                found.extend(
                    std::iter::once(value)
                        .chain(listed)
                        .chain(repeated)
                        .filter_map(Value::as_str)
                        .map(str::to_owned),
                );
                return;
            }
            Some(_) => {}
            None => {
                if let Some(target) = catalog.resolve(reference) {
                    follow(target, value);
                }
            }
        }
    }
    for key in ["allOf", "anyOf", "oneOf"] {
        for part in schema
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            follow(part, value);
        }
    }
    match value {
        Value::Object(entries) => {
            let properties = schema.get("properties").and_then(Value::as_object);
            for (key, entry) in entries {
                let known = properties.and_then(|properties| properties.get(key));
                if let Some(known) = known.or_else(|| schema.get("additionalProperties")) {
                    follow(known, entry);
                }
            }
        }
        Value::Array(entries) => {
            let first = schema
                .get("prefixItems")
                .and_then(Value::as_array)
                .map_or([].as_slice(), Vec::as_slice);
            for (index, entry) in entries.iter().enumerate() {
                if let Some(known) = first.get(index).or_else(|| schema.get("items")) {
                    follow(known, entry);
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
#[path = "check_tests.rs"]
mod tests;
