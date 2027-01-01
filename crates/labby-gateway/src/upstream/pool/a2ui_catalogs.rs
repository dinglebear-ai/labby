//! The A2UI catalogs that servers and clients say they know.

use std::collections::BTreeSet;

use rmcp::model::JsonObject;
use serde_json::{Value, json};

use super::a2ui::A2UI_VERSION;

/// The catalog ids a server's `org.a2ui/ui` settings offer.
fn offered_catalogs(settings: &JsonObject) -> impl Iterator<Item = &str> {
    settings
        .get("agentCapabilities")
        .and_then(|agent| {
            agent
                .get(A2UI_VERSION)?
                .get("supportedCatalogIds")?
                .as_array()
        })
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

/// Most catalog ids Labby advertises for all servers behind it.
const MAX_ADVERTISED_CATALOGS: usize = 64;

/// One `org.a2ui/ui` entry for everything a caller reaches through Labby:
/// Labby's `own` catalogs first, then those of the upstreams.
///
/// `acceptsInlineCatalogs` is true only when every server behind the entry says
/// so, because a client cannot tell them apart.
#[must_use]
pub fn advertised_settings<'a>(
    own: Option<&[String]>,
    upstreams: impl IntoIterator<Item = &'a JsonObject>,
) -> Option<JsonObject> {
    let mut seen = BTreeSet::new();
    let mut catalogs = Vec::new();
    let mut inline = own.is_none();
    let mut declared = own.is_some();
    let mut add = |id: &str| {
        if catalogs.len() < MAX_ADVERTISED_CATALOGS && seen.insert(id.to_owned()) {
            catalogs.push(id.to_owned());
        }
    };
    own.into_iter().flatten().for_each(|id| add(id));
    for settings in upstreams {
        declared = true;
        offered_catalogs(settings).for_each(&mut add);
        inline &= settings.get("agentCapabilities").and_then(|agent| {
            agent
                .get(A2UI_VERSION)?
                .get("acceptsInlineCatalogs")?
                .as_bool()
        }) == Some(true);
    }
    declared.then(|| {
        let mut settings = JsonObject::new();
        if !catalogs.is_empty() {
            settings.insert(
                "agentCapabilities".to_owned(),
                json!({ A2UI_VERSION: {
                    "supportedCatalogIds": catalogs,
                    "acceptsInlineCatalogs": inline,
                }}),
            );
        }
        settings
    })
}

/// Drop the definitions in a client's inline catalogs, which can be far larger
/// than the settings Labby forwards. Their ids stay, among the supported ones,
/// as far as the settings fit in `limit` bytes with them.
pub(super) fn without_inline_catalogs(settings: &mut JsonObject, limit: usize) {
    let mut inline = Vec::new();
    for version in renderer_versions(settings) {
        inline.push(version.remove("inlineCatalogs"));
    }
    let Ok(used) = serde_json::to_vec(settings) else {
        return;
    };
    let mut room = limit.saturating_sub(used.len());
    for (version, inline) in renderer_versions(settings).zip(inline) {
        let Some(Value::Array(inline)) = inline else {
            continue;
        };
        let mut ids: Vec<Value> = match version.get("supportedCatalogIds") {
            Some(Value::Array(ids)) => ids.clone(),
            Some(_) => continue,
            None => Vec::new(),
        };
        let known = ids.len();
        let mut left = room;
        if known == 0 {
            left = left.saturating_sub(r#""supportedCatalogIds":[],"#.len());
        }
        for id in inline.iter().filter_map(|catalog| catalog.get("catalogId")) {
            // As JSON, with the comma before the next one.
            let size = id.as_str().map(|_| id.to_string().len() + 1);
            if let Some(size) = size.filter(|size| *size <= left)
                && !ids.contains(id)
            {
                left -= size;
                ids.push(id.clone());
            }
        }
        if ids.len() > known {
            room = left;
            version.insert("supportedCatalogIds".to_owned(), Value::Array(ids));
        }
    }
}

/// What a client's settings say for each A2UI version it draws.
fn renderer_versions(settings: &mut JsonObject) -> impl Iterator<Item = &mut JsonObject> {
    settings
        .get_mut("rendererCapabilities")
        .and_then(Value::as_object_mut)
        .into_iter()
        .flat_map(|versions| versions.values_mut())
        .filter_map(Value::as_object_mut)
}

#[cfg(test)]
#[path = "a2ui_catalogs_tests.rs"]
mod tests;
