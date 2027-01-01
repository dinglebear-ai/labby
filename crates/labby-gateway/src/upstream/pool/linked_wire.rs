//! What two linked Labbys say to each other about what each can reach.
//!
//! With Code Mode on, a Labby's `tools/list` holds only its own entry points,
//! so a Labby that has another one as an upstream sees one server with two
//! tools. A Labby therefore also answers [`LINKED_LIST_METHOD`]: the tools and
//! saved snippets this caller could use through its `codemode`, under the names
//! they have there. A listed tool is called with an ordinary `tools/call` named
//! `<namespace>::<tool>` that carries [`LINKED_EXTENSION_KEY`] in `_meta`, so
//! progress, elicitation, cancellation and MCP Apps work as for any upstream.
//!
//! The marker grants nothing: a Labby serves a marked call under the same rules
//! as a `codemode` run by the same caller. The contract for other clients is
//! `docs/contracts/linked-labby.md`.

use std::collections::BTreeMap;

use labby_codemode::snippet::store::SnippetInputSpec;
use rmcp::model::{MetaObject, RequestMetaObject, Tool};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Extension key a Labby declares, and the `_meta` key of a marked call.
pub const LINKED_EXTENSION_KEY: &str = "ai.dinglebear.labby/linked";
/// Method that lists what is behind a Labby.
pub const LINKED_LIST_METHOD: &str = "ai.dinglebear.labby/linked/list";
/// Most Labbys a marked call may pass through.
pub const MAX_LINK_HOPS: u64 = 8;
/// Revision of the empty answer of a Labby that lists nothing this way, since
/// its `tools/list` already has what there is.
pub const NOT_LISTED_REVISION: &str = "empty";
/// Longest namespace, tool or snippet name taken from a linked Labby.
pub const MAX_LINKED_NAME_BYTES: usize = 256;

/// Settings under [`LINKED_EXTENSION_KEY`] in the server's capabilities.
#[must_use]
pub fn linked_extension_settings() -> serde_json::Map<String, Value> {
    serde_json::Map::from_iter([
        ("list".to_owned(), Value::Bool(true)),
        ("instance".to_owned(), Value::from(instance_id())),
    ])
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LinkedListParams {
    /// Instance ids of the Labbys this list is for. Rows that lead back to one
    /// of them are left out, so two Labbys linked to each other do not list
    /// each other's copies of their own tools.
    pub via: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    /// Revision the caller holds. The answer is `unchanged` if it still stands.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LinkedListResult {
    /// The answering Labby's instance id.
    pub instance: String,
    /// Identifies the whole list, not this page.
    pub revision: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unchanged: bool,
    /// Something was still being fetched and is missing: ask again soon.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
    /// Rows that lead back to a Labby in [`LinkedListParams::via`] are left out.
    /// An older Labby does not say, so a missing field counts as yes.
    #[serde(default = "unsaid")]
    pub leads_back: bool,
    /// Labbys behind the answering one whose tools are not all in this list,
    /// though code there can call them: each as the instance ids on the way to
    /// it, nearest first. An empty way means the answering one itself.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub gaps: Vec<Vec<String>>,
    /// Largest `_meta["ai.dinglebear.labby/responseBudget"]` a `codemode` call
    /// may ask for. Zero when budgets are off.
    pub max_programmatic_response_bytes: u64,
    /// [`LinkedEntry`] values. Kept as JSON so that one entry a caller does not
    /// understand does not cost it the others.
    pub entries: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

const fn unsaid() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
#[allow(clippy::large_enum_variant)] // most entries are tools
pub enum LinkedEntry {
    #[serde(rename_all = "camelCase")]
    Tool {
        namespace: String,
        tool: Tool,
        /// Upstream names that lead to the namespace from the answering Labby,
        /// for its prompts and resources. Empty when it is its own upstream.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        address: Vec<String>,
        /// Instance ids of the Labbys behind the answering one, nearest first.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        path: Vec<String>,
    },
    #[serde(rename_all = "camelCase")]
    Snippet {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tags: Vec<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        inputs: BTreeMap<String, SnippetInputSpec>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        path: Vec<String>,
    },
}

impl LinkedEntry {
    #[must_use]
    pub fn path(&self) -> &[String] {
        match self {
            Self::Tool { path, .. } | Self::Snippet { path, .. } => path,
        }
    }

    /// Name that fixes the entry's place in the list.
    #[must_use]
    pub fn sort_key(&self) -> (u8, &str, &str) {
        match self {
            Self::Tool {
                namespace, tool, ..
            } => (0, namespace, tool.name.as_ref()),
            Self::Snippet { name, .. } => (1, name, ""),
        }
    }
}

/// This process's id among linked Labbys. It only tells them apart, so it is
/// made up at start and never stored.
#[must_use]
pub fn instance_id() -> &'static str {
    static INSTANCE: std::sync::LazyLock<String> =
        std::sync::LazyLock::new(|| uuid::Uuid::new_v4().simple().to_string());
    &INSTANCE
}

/// Labbys a marked request already passed through, or `None` without a marker.
#[must_use]
pub fn marked_hops(meta: Option<&RequestMetaObject>) -> Option<u64> {
    let marker = meta?.0.0.get(LINKED_EXTENSION_KEY)?;
    Some(marker.get("hops").and_then(Value::as_u64).unwrap_or(1))
}

/// Whether a marked request comes from a read-only run. It only takes away: the
/// Labby that gets it cannot tell from the credential alone.
#[must_use]
pub fn marked_read_only(meta: Option<&RequestMetaObject>) -> bool {
    meta.and_then(|meta| meta.0.0.get(LINKED_EXTENSION_KEY)?.get("readOnly"))
        == Some(&Value::Bool(true))
}

/// Mark META as a call that has passed through HOPS Labbys, from a run that may
/// only read when READ_ONLY.
pub fn mark(meta: &mut Option<RequestMetaObject>, hops: u64, read_only: bool) {
    let mut marker = json!({ "hops": hops });
    if read_only {
        marker["readOnly"] = Value::Bool(true);
    }
    meta.get_or_insert_with(RequestMetaObject::default)
        .0
        .0
        .insert(LINKED_EXTENSION_KEY.to_owned(), marker);
}

/// Mark META as a request for a list of prompts, resources or templates that
/// this Labby makes for the ones in VIA and for itself.
pub(super) fn mark_list(meta: &mut Option<RequestMetaObject>, via: &[String]) {
    mark(meta, via.len() as u64 + 1, false);
    if let Some(marker) = (meta.as_mut()).and_then(|meta| meta.0.0.get_mut(LINKED_EXTENSION_KEY)) {
        let via = via.iter().map(String::as_str).chain([instance_id()]);
        marker["via"] = via.collect();
    }
}

/// The Labbys a marked list is for. Empty when no Labby asks.
#[must_use]
pub fn marked_via(meta: Option<&RequestMetaObject>) -> Vec<String> {
    ids(
        meta.and_then(|meta| meta.0.0.get(LINKED_EXTENSION_KEY)),
        "via",
    )
}

fn ids(marker: Option<&Value>, field: &str) -> Vec<String> {
    marker
        .and_then(|marker| marker.get(field)?.as_array())
        .into_iter()
        .flatten()
        .filter_map(|id| id.as_str().map(str::to_owned))
        .collect()
}

/// Note on a listed row that it is behind the Labby INSTANCE.
pub(super) fn set_behind(meta: &mut Option<MetaObject>, instance: &str) {
    let meta = &mut meta.get_or_insert_with(MetaObject::default).0;
    let mut path = vec![instance.to_owned()];
    path.extend(ids(meta.get(LINKED_EXTENSION_KEY), "path"));
    meta.insert(LINKED_EXTENSION_KEY.to_owned(), json!({ "path": path }));
}

/// Whether a listed row goes into an answer for the Labbys in VIA: not when it
/// leads back to one of them, or further than a call may go. Others do not see
/// which Labbys it is behind.
pub fn pass_on(meta: &mut Option<MetaObject>, via: &[String]) -> bool {
    let Some(fields) = meta else { return true };
    if via.is_empty() {
        if fields.0.remove(LINKED_EXTENSION_KEY).is_some() && fields.0.is_empty() {
            *meta = None;
        }
        return true;
    }
    let path = ids(fields.0.get(LINKED_EXTENSION_KEY), "path");
    path.len() < MAX_LINK_HOPS as usize && !path.iter().any(|id| via.contains(id))
}

/// Whether TOOL is a descriptor from behind a linked Labby.
pub fn is_linked_tool(tool: &Tool) -> bool {
    super::linked::is_linked_tool(tool)
}

/// Remove the marker, for a call that leaves the linked Labbys.
pub fn clear_mark(meta: &mut Option<RequestMetaObject>) {
    if let Some(meta) = meta {
        meta.0.0.remove(LINKED_EXTENSION_KEY);
    }
}

/// Whether NAME, sent by a linked Labby, can be one part of a
/// `<namespace>::<tool>` id.
#[must_use]
pub fn usable_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_LINKED_NAME_BYTES
        && name == name.trim()
        && !name.contains("::")
        && !name.chars().any(char::is_control)
}

#[cfg(test)]
#[path = "linked_wire_tests.rs"]
mod tests;
