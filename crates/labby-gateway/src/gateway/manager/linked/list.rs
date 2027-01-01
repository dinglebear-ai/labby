//! Answering `ai.dinglebear.labby/linked/list`: what a linked Labby may show
//! its own callers of this one.
//!
//! The rows are the caller's own Code Mode catalog, so a linked Labby never
//! learns of more than this caller could already find with `codemode.search`.
//! Left out are Labby's own services and the entry tools of further Labbys,
//! which every Labby has itself, and the snippets that ship with Labby. A
//! further Labby without Code Mode is an ordinary server here.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use labby_codemode::snippet::store::SnippetSource;
use labby_codemode::{CodeModeCaller, CodeModeSurface, ToolScope, discovery_render_params};
use labby_runtime::error::ToolError;
use labby_runtime::gateway_config::{IN_PROCESS_UPSTREAM_PREFIX, UpstreamConfig};
use rmcp::model::Tool;
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use tracing::Instrument as _;

use super::GatewayManager;
use crate::gateway::code_mode::code_mode_host::{
    oauth_subject, runtime_owner, tool_is_explicitly_read_only,
};
use crate::labels::CalledTool;
use crate::upstream::pool::a2ui::withhold_tool_surfaces;
use crate::upstream::pool::linked_wire::{
    LINKED_EXTENSION_KEY, LinkedEntry, LinkedListParams, LinkedListResult, MAX_LINK_HOPS,
    instance_id, usable_name,
};
use crate::upstream::types::UpstreamTool;

/// Bytes of entries in one page. One larger entry gets a page of its own.
const PAGE_BYTES: usize = 512 * 1024;
const PAGE_ENTRIES: usize = 1_000;
/// Lists kept for their next pages, and for how long.
const KEPT_LISTS: usize = 16;
const KEPT_FOR: Duration = Duration::from_secs(60);

/// How long an answer waits for upstreams that are still connecting.
const CATALOG_WAIT: Duration = Duration::from_secs(3);
/// How long after someone's first list an upstream that is missing from it
/// counts as still connecting.
const STARTING_FOR: Duration = Duration::from_secs(60);
/// Connections kept for one person close after this long without use, and then
/// have to open again.
const FORGOTTEN_AFTER: Duration = Duration::from_secs(300);

/// Whether SUBJECT began to ask for lists only a moment ago.
fn starting(subject: Option<&str>) -> bool {
    type Asked = HashMap<Option<String>, (Instant, Instant)>;
    static ASKED: LazyLock<Mutex<Asked>> = LazyLock::new(Mutex::default);
    let now = Instant::now();
    let mut asked = ASKED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    asked.retain(|_, (_, last)| now.duration_since(*last) < FORGOTTEN_AFTER);
    let (first, last) = asked
        .entry(subject.map(str::to_owned))
        .or_insert((now, now));
    *last = now;
    now.duration_since(*first) < STARTING_FOR
}

/// A list that did not fit one page. TOKEN is random and only callers that were
/// shown exactly this list have it, so a cursor cannot name anyone else's.
struct KeptList {
    token: String,
    result: LinkedListResult,
    entries: Arc<[Value]>,
    kept_at: Instant,
}

static KEPT: LazyLock<Mutex<VecDeque<KeptList>>> = LazyLock::new(Mutex::default);

fn invalid_cursor() -> ToolError {
    ToolError::InvalidParam {
        message: "the list this cursor belongs to is no longer kept; start again without it"
            .to_string(),
        param: "cursor".to_string(),
    }
}

/// The page of ENTRIES that starts at OFFSET, and where the next one starts.
fn page(entries: &[Value], offset: usize) -> (Vec<Value>, Option<usize>) {
    let mut bytes = 0_usize;
    let mut end = offset;
    for entry in entries.iter().skip(offset).take(PAGE_ENTRIES) {
        bytes = bytes.saturating_add(serde_json::to_string(entry).map_or(0, |text| text.len()));
        if end > offset && bytes > PAGE_BYTES {
            break;
        }
        end += 1;
    }
    (
        entries.get(offset..end).unwrap_or_default().to_vec(),
        (end < entries.len()).then_some(end),
    )
}

fn answer(kept: &KeptList, offset: usize) -> LinkedListResult {
    let (entries, next) = page(&kept.entries, offset);
    LinkedListResult {
        entries,
        next_cursor: next.map(|next| format!("{}:{next}", kept.token)),
        ..kept.result.clone()
    }
}

/// The first page of ENTRIES, which are kept when there are more pages. Callers
/// that see the same list share it.
fn first_page(result: LinkedListResult, entries: Vec<Value>) -> LinkedListResult {
    let mut list = KeptList {
        token: uuid::Uuid::new_v4().simple().to_string(),
        result,
        entries: entries.into(),
        kept_at: Instant::now(),
    };
    let first = answer(&list, 0);
    if first.next_cursor.is_none() {
        return first;
    }
    let mut kept = KEPT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    kept.retain(|list| list.kept_at.elapsed() < KEPT_FOR);
    let same = kept.iter().position(|other| {
        other.result.revision == list.result.revision && other.result.partial == list.result.partial
    });
    if let Some(same) = same.and_then(|same| kept.remove(same)) {
        list.token = same.token;
        list.entries = same.entries;
    }
    let first = answer(&list, 0);
    kept.push_back(list);
    while kept.len() > KEPT_LISTS {
        kept.pop_front();
    }
    first
}

fn continue_list(cursor: &str) -> Result<LinkedListResult, ToolError> {
    let (token, offset) = cursor.split_once(':').ok_or_else(invalid_cursor)?;
    let offset = offset.parse::<usize>().map_err(|_| invalid_cursor())?;
    let mut kept = KEPT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    kept.retain(|list| list.kept_at.elapsed() < KEPT_FOR);
    kept.iter()
        .find(|list| list.token == token && offset < list.entries.len())
        .map(|list| answer(list, offset))
        .ok_or_else(invalid_cursor)
}

/// Drop what a descriptor says about widgets and A2UI surfaces, for an upstream
/// whose UI this Labby does not pass on.
fn without_widgets(tool: &mut Tool) {
    withhold_tool_surfaces(tool);
    if let Some(meta) = tool.meta.as_mut() {
        meta.0.remove("ui");
        meta.0.remove("openai/outputTemplate");
    }
}

fn passes_apps(config: Option<&UpstreamConfig>) -> bool {
    config.is_some_and(|config| config.proxy_resources && config.proxy_apps)
}

impl GatewayManager {
    /// Answer PARAMS for CALLER, whose run would have SCOPE. RESOURCES says
    /// whether the caller's route has MCP resources, which widgets need.
    pub async fn list_for_linked_labby(
        &self,
        params: LinkedListParams,
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
        resources: bool,
    ) -> Result<LinkedListResult, ToolError> {
        if let Some(cursor) = &params.cursor {
            return continue_list(cursor);
        }
        let mut result = LinkedListResult {
            instance: instance_id().to_owned(),
            max_programmatic_response_bytes: self
                .code_mode_config()
                .await
                .max_programmatic_response_bytes
                as u64,
            ..LinkedListResult::default()
        };
        let entries = if params.via.iter().any(|instance| instance == instance_id()) {
            result.leads_back = true;
            Vec::new()
        } else {
            let (entries, said) = self
                .linked_entries(&params.via, caller, surface, scope, resources)
                .await?;
            result.partial = said.partial;
            result.leads_back = said.leads_back;
            result.gaps = said.gaps;
            entries
        };
        let mut digest = Sha256::new();
        // After a restart the asker must learn the new id, or it no longer sees
        // that an entry leads back here.
        digest.update(instance_id());
        for entry in &entries {
            digest.update(serde_json::to_vec(entry).unwrap_or_default());
            digest.update(b"\n");
        }
        digest.update(result.max_programmatic_response_bytes.to_be_bytes());
        digest.update([u8::from(result.leads_back)]);
        digest.update(format!("{:?}", result.gaps));
        result.revision = hex::encode(digest.finalize());
        if params.revision.as_ref() == Some(&result.revision) {
            result.unchanged = true;
            return Ok(result);
        }
        Ok(first_page(result, entries))
    }

    async fn linked_entries(
        &self,
        via: &[String],
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
        resources: bool,
    ) -> Result<(Vec<Value>, LinkedListResult), ToolError> {
        let (tools, starting) = self.tools_for_linked_labby(caller, surface, scope).await?;
        let view = self.linked_view_for_relay(caller, scope).await;
        let config = self.current_config().await;
        let config_of = |name: &str| {
            config
                .upstream
                .iter()
                .find(|upstream| upstream.name == name)
        };
        let shown = tools
            .iter()
            .map(|tool| tool.upstream_name.as_ref())
            .collect();
        let leads_back = |path: &[String]| {
            path.len() as u64 >= MAX_LINK_HOPS || path.iter().any(|instance| via.contains(instance))
        };

        let mut entries = Vec::new();
        let mut left_out = false;
        for row in &tools {
            let namespace = row.upstream_name.as_ref();
            if namespace.starts_with(IN_PROCESS_UPSTREAM_PREFIX)
                || view.leaves_out(namespace, row.tool.name.as_ref())
                || !scope.allows(namespace, row.tool.name.as_ref())
                || (scope.is_read_only() && !tool_is_explicitly_read_only(row))
            {
                continue;
            }
            let mut tool = row.tool.clone();
            if !resources || !passes_apps(config_of(namespace)) {
                without_widgets(&mut tool);
            }
            crate::labels::label_listed_tool(
                &CalledTool::new(
                    namespace,
                    &format!("{namespace}::{}", row.tool.name),
                    &row.tool.name,
                ),
                &mut tool,
            );
            entries.push(LinkedEntry::Tool {
                namespace: namespace.to_owned(),
                tool,
                address: Vec::new(),
                path: Vec::new(),
            });
        }
        for namespace in &view.namespaces {
            if !view.listed(&namespace.link, &shown)
                || scope
                    .allowed_namespaces()
                    .is_some_and(|allowed| !allowed.contains(&namespace.link))
            {
                continue;
            }
            for (name, linked) in namespace.tools() {
                if leads_back(&linked.path) {
                    left_out = true;
                    continue;
                }
                if scope.is_read_only() && !tool_is_explicitly_read_only(&linked.tool) {
                    continue;
                }
                let mut tool = linked.tool.tool.clone();
                tool.name = name.clone().into();
                if let Some(meta) = tool.meta.as_mut() {
                    meta.0.remove(LINKED_EXTENSION_KEY);
                }
                if !resources || !passes_apps(config_of(&namespace.link)) {
                    without_widgets(&mut tool);
                }
                crate::labels::label_listed_tool(
                    &CalledTool::new(
                        &namespace.link,
                        &format!("{}::{name}", namespace.name),
                        &linked.tool.tool.name,
                    ),
                    &mut tool,
                );
                entries.push(LinkedEntry::Tool {
                    namespace: namespace.name.clone(),
                    tool,
                    address: std::iter::once(namespace.link.clone())
                        .chain(namespace.address())
                        .collect(),
                    path: linked.path.clone(),
                });
            }
        }

        if discovery_render_params(caller, surface, scope).0 {
            let local = crate::gateway::code_mode::search::saved_snippets(self).await?;
            let names = local.iter().map(|info| info.name.clone()).collect();
            entries.extend(
                local
                    .into_iter()
                    .filter(|info| info.source != SnippetSource::Builtin)
                    .map(|info| LinkedEntry::Snippet {
                        name: info.name,
                        description: info.description,
                        tags: info.tags,
                        inputs: info.inputs,
                        path: Vec::new(),
                    }),
            );
            for (name, link, remote) in view.snippet_names(&names) {
                if !view.listed(link, &shown) {
                    continue;
                }
                let Some(snippet) = view
                    .links
                    .get(link)
                    .and_then(|(_, state)| state.catalog.as_ref()?.snippets.get(remote).cloned())
                else {
                    continue;
                };
                if leads_back(&snippet.path) {
                    continue;
                }
                entries.push(LinkedEntry::Snippet {
                    name,
                    description: snippet.description,
                    tags: snippet.tags,
                    inputs: snippet.inputs,
                    path: snippet.path,
                });
            }
        }

        entries.retain(|entry| match entry {
            LinkedEntry::Tool {
                namespace, tool, ..
            } => usable_name(namespace) && usable_name(&tool.name),
            LinkedEntry::Snippet { name, .. } => usable_name(name),
        });
        entries.sort_by(|a, b| a.sort_key().cmp(&b.sort_key()));
        let entries = entries
            .iter()
            .map(serde_json::to_value)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| {
                ToolError::internal_message(format!("cannot serialize the linked list: {error}"))
            })?;
        let mut gaps = view.gaps();
        gaps.retain(|path| !leads_back(path));
        // Code here can call a server that is down once it is back.
        if view.failed() || self.some_server_is_down(scope).await {
            gaps.insert(Vec::new());
        }
        let said = LinkedListResult {
            partial: starting || view.incomplete(),
            leads_back: left_out,
            gaps: gaps.into_iter().collect(),
            ..LinkedListResult::default()
        };
        Ok((entries, said))
    }

    /// Whether an upstream in SCOPE has no list of its tools now. One that each
    /// person signs in to says nothing here: without a sign-in, code cannot call
    /// it either.
    async fn some_server_is_down(&self, scope: &ToolScope) -> bool {
        let allowed = self.scope_upstreams(scope).await;
        let (config, pool) = self.published_config_and_pool().await;
        let Some(pool) = pool else {
            return true;
        };
        for upstream in &config.upstream {
            if upstream.enabled
                && upstream.priority > 0.0
                && upstream.oauth.is_none()
                && allowed
                    .as_ref()
                    .is_none_or(|allowed| allowed.contains(&upstream.name))
                && !pool.lists_tools(&upstream.name).await
            {
                return true;
            }
        }
        false
    }

    /// The caller's own catalog, and whether more of it is on its way. A Labby
    /// that just started connects its upstreams first; the one that asks would
    /// wait for all of them, and two linked to each other for one another. So
    /// that goes on in the background and this answers with what is there.
    async fn tools_for_linked_labby(
        &self,
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
    ) -> Result<(Vec<UpstreamTool>, bool), ToolError> {
        let owner = runtime_owner(caller, surface);
        let subject = oauth_subject(caller).map(str::to_owned);
        let allowed = self.scope_upstreams(scope).await;
        let tools = |cold: bool| {
            let (manager, owner) = (self.clone(), owner.clone());
            let (subject, allowed) = (subject.clone(), allowed.clone());
            async move {
                manager
                    .code_mode_catalog_tools_allowed(
                        cold,
                        Some(&owner),
                        subject.as_deref(),
                        allowed.as_ref(),
                    )
                    .await
            }
        };
        let mut all = tokio::spawn(tools(true).in_current_span());
        match tokio::time::timeout(CATALOG_WAIT, &mut all).await {
            Ok(Ok(tools)) => {
                let tools = tools?;
                let starting = self
                    .still_starting(&tools, subject.as_deref(), allowed.as_ref())
                    .await;
                Ok((tools, starting))
            }
            Ok(Err(error)) => Err(ToolError::internal_message(format!(
                "listing the tools failed: {error}"
            ))),
            Err(_) => Ok((tools(false).await?, true)),
        }
    }

    /// Whether an upstream among ALLOWED may still be connecting for SUBJECT,
    /// whose catalog holds TOOLS so far. One that never answers does not count
    /// for long.
    async fn still_starting(
        &self,
        tools: &[UpstreamTool],
        subject: Option<&str>,
        allowed: Option<&BTreeSet<String>>,
    ) -> bool {
        if !starting(subject) {
            return false;
        }
        let (config, pool) = self.published_config_and_pool().await;
        let Some(pool) = pool else {
            return true;
        };
        for upstream in &config.upstream {
            if !upstream.enabled
                || upstream.priority <= 0.0
                || allowed.is_some_and(|allowed| !allowed.contains(&upstream.name))
                || tools
                    .iter()
                    .any(|tool| *tool.upstream_name == *upstream.name)
            {
                continue;
            }
            // Someone's own connection says nothing until it lists tools.
            let answered = if upstream.oauth.is_some() {
                subject.is_none()
            } else {
                pool.has_answered(&upstream.name).await
            };
            if !answered {
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
#[path = "list_tests.rs"]
mod tests;
