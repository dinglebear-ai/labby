//! Labby's own MCP prompts: the entries it adds to an app's prompt menu.
//!
//! A person picks a prompt, so the menu stays short. It holds the skills and
//! snippets that the operator put there (`[gateway].prompt_menu`), then one
//! general entry each for skills, snippets, Stash files and actions, whose
//! arguments complete to everything the caller can open. Nothing here widens
//! access: each list comes from the same caller-scoped source as the matching
//! tool, and a prompt's text only asks the agent to make a call that the caller
//! could make anyway.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use rmcp::RoleServer;
use rmcp::model::{CompletionInfo, GetPromptResult, Prompt, PromptMessage, Role};
use rmcp::service::RequestContext;
use serde_json::{Map, Value, json};

use crate::dispatch::error::ToolError;
#[cfg(feature = "skills")]
use crate::mcp::context::code_mode_read_scope_allowed;
use crate::mcp::context::{auth_context_from_extensions, tool_execute_scope_allowed};
use crate::mcp::peer_contract::{NativeRouterAudience, native_router_visible};
use crate::mcp::server::LabMcpServer;

mod actions;
mod files;
#[cfg(feature = "skills")]
mod skills;
#[cfg(feature = "gateway")]
mod snippets;

pub(crate) use files::{FILE_ID_ARGUMENT, is_file_template};

#[cfg(feature = "skills")]
const USE_SKILL: &str = "use-skill";
#[cfg(feature = "gateway")]
const RUN_SNIPPET: &str = "run-snippet";
const USE_FILE: &str = "use-file";
const RUN_ACTION: &str = "run-action";

/// Names of the entries that are not pinned, for contract comparisons in tests.
#[cfg(all(test, feature = "proxy-testkit"))]
pub(crate) const GENERAL_PROMPTS: [&str; 4] = ["use-skill", "run-snippet", USE_FILE, RUN_ACTION];

/// How long the menu waits for the servers that own its pinned skills.
#[cfg(feature = "gateway")]
const MENU_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
/// How long suggestions and choices wait for connected servers before they go by
/// what this Labby has itself.
#[cfg(feature = "skills")]
const SUGGESTION_WAIT: std::time::Duration = std::time::Duration::from_secs(3);
/// The most a catalog inside a prompt may take of the chat.
const MAX_CATALOG_BYTES: usize = 24 * 1024;
/// The longest description in a menu or catalog row.
const MAX_ROW_DESCRIPTION: usize = 240;

/// The argument values of a prompt or completion request, by name.
pub(crate) type Arguments = HashMap<String, String>;

/// How the caller's agent reaches one of Labby's services.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Door {
    /// `callTool("labby::<service>", …)` inside the `codemode` tool.
    CodeMode,
    /// The service's own tool.
    Tool,
}

/// What this request's caller can reach, read once per prompt request.
struct Reach<'a> {
    server: &'a LabMcpServer,
    context: &'a RequestContext<RoleServer>,
    doors: BTreeMap<&'static str, Door>,
    /// The Code Mode tool this caller has, if any.
    #[cfg_attr(
        not(feature = "skills"),
        allow(dead_code, reason = "only skill prompts read it")
    )]
    code_mode_tool: Option<&'static str>,
}

impl<'a> Reach<'a> {
    async fn new(server: &'a LabMcpServer, context: &'a RequestContext<RoleServer>) -> Self {
        let mut doors = BTreeMap::new();
        let mut code_mode_tool = None;
        if server.route_scope.exposes_tools() {
            let contract = server.peer_contract_for_request(context);
            let visibility = contract.code_mode_visibility().await;
            let audience = NativeRouterAudience {
                native_stash_caller: contract.audience.native_stash_caller,
                code_mode_native_reachable: contract.code_mode_native_reachable().await,
                server_logs_app_visible: false,
            };
            // The namespace can be ready while Code Mode itself is off.
            #[cfg(feature = "gateway")]
            let native: BTreeSet<String> = if visibility.exposes_synthetic_tools() {
                server
                    .code_mode_native_tool_descriptors(context)
                    .await
                    .into_iter()
                    .map(|tool| tool.name.into_owned())
                    .collect()
            } else {
                BTreeSet::new()
            };
            #[cfg(not(feature = "gateway"))]
            let native: BTreeSet<String> = BTreeSet::new();
            for service in server.registry.services() {
                // The library's own tool needs context that a prompt cannot give.
                if service.name == "skills"
                    || !server.service_visible_on_mcp(service.name)
                    || (service.name == "stash" && !audience.native_stash_caller)
                {
                    continue;
                }
                if native.contains(service.name) {
                    doors.insert(service.name, Door::CodeMode);
                } else if server.registry.tool_projection_mode().includes_router()
                    && native_router_visible(visibility, service.name, audience)
                {
                    doors.insert(service.name, Door::Tool);
                }
            }
            if visibility.exposes_synthetic_tools() {
                let auth = auth_context_from_extensions(&context.extensions);
                if tool_execute_scope_allowed(auth) {
                    code_mode_tool = Some("codemode");
                } else {
                    #[cfg(feature = "gateway")]
                    if code_mode_read_scope_allowed(auth)
                        && server.code_mode_read_tool_enabled_on_mcp().await
                    {
                        code_mode_tool = Some("codemode_read");
                    }
                }
            }
        }
        Self {
            server,
            context,
            doors,
            code_mode_tool,
        }
    }

    /// Tell the agent how to make one call of a Labby service.
    fn call_text(&self, service: &str, action: &str, params: &Map<String, Value>) -> String {
        let payload = pretty(&json!({ "action": action, "params": params }));
        match self.doors.get(service) {
            Some(Door::CodeMode) => format!(
                "Call Labby's `codemode` tool with this code:\n```js\nasync () => callTool(\"labby::{service}\", {payload})\n```"
            ),
            _ => format!("Call Labby's `{service}` tool with:\n```json\n{payload}\n```"),
        }
    }

    /// A skill's text is a resource, or comes through Code Mode.
    #[cfg(feature = "skills")]
    fn can_read_skills(&self) -> bool {
        self.server.route_scope.exposes_skills()
            && (self.server.route_scope.exposes_resources() || self.code_mode_tool.is_some())
            && code_mode_read_scope_allowed(auth_context_from_extensions(&self.context.extensions))
    }

    /// Snippets run with the caller's execute authority.
    #[cfg(feature = "gateway")]
    fn can_run_snippets(&self) -> bool {
        self.server.gateway_manager.is_some()
            && self.doors.contains_key("snippets")
            && tool_execute_scope_allowed(auth_context_from_extensions(&self.context.extensions))
    }

    fn can_use_files(&self) -> bool {
        self.server.file_stash_resources_visible(self.context)
            && self.server.native_stash_caller(self.context)
    }
}

/// Whether a Project-bound caller is asking. Its catalog holds only what the
/// Project publishes, and Labby's own prompts are not part of that.
fn project_bound(context: &RequestContext<RoleServer>) -> bool {
    #[cfg(feature = "gateway")]
    {
        !matches!(
            crate::mcp::bound_access::project_execution_binding(
                &context.extensions,
                std::time::SystemTime::now(),
            ),
            crate::mcp::bound_access::ProjectExecutionBinding::Legacy
        )
    }
    #[cfg(not(feature = "gateway"))]
    {
        let _ = context;
        false
    }
}

impl LabMcpServer {
    /// Whether another Labby is asking, or this Labby's own gateway through a
    /// built-in peer. Its agent cannot use these prompts: they name this
    /// server's tools, and the outer Labby has the same prompts for its own.
    fn asked_by_a_labby(&self, context: &RequestContext<RoleServer>) -> bool {
        #[cfg(feature = "gateway")]
        {
            self.transport_label == crate::mcp::in_process_peer::IN_PROCESS_TRANSPORT_LABEL
                || !labby_gateway::upstream::pool::linked_wire::marked_via(Some(&context.meta))
                    .is_empty()
        }
        #[cfg(not(feature = "gateway"))]
        {
            let _ = context;
            false
        }
    }

    /// The prompts Labby offers this caller, in menu order.
    pub(crate) async fn labby_prompts(&self, context: &RequestContext<RoleServer>) -> Vec<Prompt> {
        if project_bound(context) || self.asked_by_a_labby(context) {
            return Vec::new();
        }
        let reach = Reach::new(self, context).await;
        let mut prompts = self.pinned_prompts(&reach).await;
        #[cfg(feature = "skills")]
        if reach.can_read_skills() {
            prompts.push(skills::prompt());
        }
        #[cfg(feature = "gateway")]
        if reach.can_run_snippets() {
            prompts.push(snippets::prompt());
        }
        if reach.can_use_files() && files::ready(&reach).await {
            prompts.push(files::prompt());
        }
        if !reach.services().is_empty() {
            prompts.push(actions::prompt());
        }
        prompts
            .into_iter()
            .map(super::native_metadata::native_prompt)
            .collect()
    }

    /// The operator's own menu entries that this caller can open.
    async fn pinned_prompts(&self, reach: &Reach<'_>) -> Vec<Prompt> {
        #[cfg(feature = "gateway")]
        {
            use futures::future::join_all;
            use labby_runtime::gateway_config::{MAX_PROMPT_MENU_ITEMS, PromptMenuItem};
            let Some(manager) = &self.gateway_manager else {
                return Vec::new();
            };
            let menu = manager.prompt_menu().await;
            if menu.is_empty() {
                return Vec::new();
            }
            let items: Vec<PromptMenuItem<'_>> = menu
                .iter()
                .take(MAX_PROMPT_MENU_ITEMS)
                .filter_map(|entry| PromptMenuItem::parse(entry))
                .collect();
            let snippets = if items
                .iter()
                .any(|item| matches!(item, PromptMenuItem::Snippet(_)))
            {
                snippets::list(reach).await.unwrap_or_default()
            } else {
                Vec::new()
            };
            let wants_skills = items
                .iter()
                .any(|item| !matches!(item, PromptMenuItem::Snippet(_)));
            let registry = if wants_skills {
                skills::registry(reach).await.ok()
            } else {
                None
            };
            let found = join_all(items.iter().map(|item| async {
                match item {
                    PromptMenuItem::Snippet(name) => snippets
                        .iter()
                        .find(|snippet| snippet.name == *name)
                        .map(snippets::pinned),
                    PromptMenuItem::Skill(_) | PromptMenuItem::SkillUri(_) => {
                        let skill =
                            skills::pinned_entry(registry.as_ref()?, *item, MENU_WAIT).await?;
                        Some(skills::pinned(*item, &skill))
                    }
                }
            }))
            .await;
            let mut names = BTreeSet::new();
            found
                .into_iter()
                .flatten()
                .filter(|prompt| names.insert(prompt.name.clone()))
                .collect()
        }
        #[cfg(not(feature = "gateway"))]
        {
            let _ = reach;
            Vec::new()
        }
    }

    /// Answer `prompts/get` for one of Labby's own prompts; `None` when Labby
    /// has no such prompt for this caller.
    pub(crate) async fn labby_prompt(
        &self,
        name: &str,
        arguments: &Arguments,
        context: &RequestContext<RoleServer>,
    ) -> Result<Option<GetPromptResult>, ToolError> {
        // A connected server's prompt is always `server/name`.
        if name.contains('/') {
            return Ok(None);
        }
        let reach = Reach::new(self, context).await;
        match name {
            RUN_ACTION => actions::get(&reach, arguments).map(Some),
            USE_FILE => {
                if !reach.can_use_files() {
                    return Ok(None);
                }
                files::get(&reach, arguments).await.map(Some)
            }
            #[cfg(feature = "skills")]
            USE_SKILL => {
                if !reach.can_read_skills() {
                    return Ok(None);
                }
                skills::get(&reach, arguments).await.map(Some)
            }
            #[cfg(feature = "gateway")]
            RUN_SNIPPET => {
                if !reach.can_run_snippets() {
                    return Ok(None);
                }
                snippets::get(&reach, arguments).await.map(Some)
            }
            _ => self.pinned_prompt(&reach, name, arguments).await,
        }
    }

    async fn pinned_prompt(
        &self,
        reach: &Reach<'_>,
        name: &str,
        arguments: &Arguments,
    ) -> Result<Option<GetPromptResult>, ToolError> {
        #[cfg(feature = "gateway")]
        {
            use labby_runtime::gateway_config::{MAX_PROMPT_MENU_ITEMS, PromptMenuItem};
            let Some(manager) = &self.gateway_manager else {
                return Ok(None);
            };
            let menu = manager.prompt_menu().await;
            let items = menu
                .iter()
                .take(MAX_PROMPT_MENU_ITEMS)
                .filter_map(|entry| PromptMenuItem::parse(entry));
            // Two entries can name one thing in two ways. The menu shows the
            // first that the caller can open, so this looks for that one too.
            for item in items {
                let found = match item {
                    PromptMenuItem::Snippet(snippet)
                        if snippets::pinned_name(snippet) == name && reach.can_run_snippets() =>
                    {
                        snippets::get_pinned(reach, snippet, arguments).await
                    }
                    PromptMenuItem::Skill(_) | PromptMenuItem::SkillUri(_)
                        if skills::pinned_name(item) == name && reach.can_read_skills() =>
                    {
                        skills::get_pinned(reach, item, arguments).await
                    }
                    _ => continue,
                };
                match found {
                    Ok(None) => {}
                    Err(error) if error.kind() == "not_found" => {}
                    found => return found,
                }
            }
            Ok(None)
        }
        #[cfg(not(feature = "gateway"))]
        {
            let _ = (reach, name, arguments);
            Ok(None)
        }
    }

    /// Suggest values for an argument of one of Labby's own prompts. `chosen`
    /// holds the arguments that the person already filled in.
    pub(crate) async fn complete_labby_prompt(
        &self,
        name: &str,
        argument: &str,
        typed: &str,
        chosen: &Arguments,
        context: &RequestContext<RoleServer>,
    ) -> CompletionInfo {
        let reach = Reach::new(self, context).await;
        match (name, argument) {
            (RUN_ACTION, "service") => actions::suggest_services(&reach, typed),
            (RUN_ACTION, "action") => {
                actions::suggest_actions(&reach, typed, chosen.get("service"))
            }
            (USE_FILE, "file") if reach.can_use_files() => files::suggest(&reach, typed).await,
            #[cfg(feature = "skills")]
            (USE_SKILL, "skill") if reach.can_read_skills() => skills::suggest(&reach, typed).await,
            #[cfg(feature = "gateway")]
            (RUN_SNIPPET, "snippet") if reach.can_run_snippets() => {
                snippets::suggest(&reach, typed).await
            }
            #[cfg(feature = "gateway")]
            _ if reach.can_run_snippets() => {
                snippets::suggest_pinned(&reach, name, argument, typed).await
            }
            _ => no_suggestions(),
        }
    }

    /// Suggest file IDs for `stash://me/files/{file_id}`, by ID or file name.
    pub(crate) async fn complete_file_template(
        &self,
        typed: &str,
        context: &RequestContext<RoleServer>,
    ) -> CompletionInfo {
        let reach = Reach::new(self, context).await;
        if !reach.can_use_files() {
            return no_suggestions();
        }
        files::suggest_ids(&reach, typed).await
    }
}

fn no_suggestions() -> CompletionInfo {
    crate::mcp::completion::completion_info(Vec::new())
}

fn user_message(description: String, text: String) -> GetPromptResult {
    GetPromptResult::new(vec![PromptMessage::new_text(Role::User, text)])
        .with_description(description)
}

fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

/// An argument's value; `None` when it was left out or left blank.
fn argument<'a>(arguments: &'a Arguments, name: &str) -> Option<&'a str> {
    arguments
        .get(name)
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
}

/// Read an argument that holds a JSON object.
fn object_argument(arguments: &Arguments, name: &str) -> Result<Map<String, Value>, ToolError> {
    let Some(text) = argument(arguments, name) else {
        return Ok(Map::new());
    };
    match serde_json::from_str(text) {
        Ok(Value::Object(object)) => Ok(object),
        _ => Err(invalid(
            name,
            format!("`{name}` must be a JSON object, such as {{\"limit\": 5}}."),
        )),
    }
}

fn invalid(param: &str, message: String) -> ToolError {
    ToolError::InvalidParam {
        message,
        param: param.to_owned(),
    }
}

/// The error for a name that the caller's catalog does not have. It names the
/// closest ones they can use.
fn unknown<'a>(
    param: &str,
    what: &str,
    typed: &str,
    names: impl IntoIterator<Item = &'a str>,
) -> ToolError {
    let close: Vec<String> = close_matches(names, typed)
        .into_iter()
        .take(5)
        .map(|name| format!("`{name}`"))
        .collect();
    let help = if close.is_empty() {
        format!("Leave `{param}` empty to see what you can use.")
    } else {
        format!("Did you mean {}?", close.join(", "))
    };
    invalid(param, format!("You have no {what} `{typed}`. {help}"))
}

fn close_matches<'a>(names: impl IntoIterator<Item = &'a str>, typed: &str) -> Vec<&'a str> {
    let typed = typed.to_lowercase();
    let words: Vec<&str> = typed
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.len() > 1)
        .collect();
    let mut scored: Vec<(usize, &str)> = names
        .into_iter()
        .filter_map(|name| {
            let folded = name.to_lowercase();
            let shared = words.iter().filter(|word| folded.contains(**word)).count();
            (shared > 0).then_some((usize::MAX - shared, name))
        })
        .collect();
    scored.sort_unstable();
    scored.dedup();
    scored.into_iter().map(|(_, name)| name).collect()
}

/// Order suggestions for what the person typed: values that start with it
/// first, then those that only contain it. Each row is `(name to match, value)`.
fn suggestions(rows: impl IntoIterator<Item = (String, String)>, typed: &str) -> CompletionInfo {
    let typed = typed.trim().to_lowercase();
    let mut matches: Vec<(bool, String, String)> = rows
        .into_iter()
        .filter_map(|(name, value)| {
            let name = name.to_lowercase();
            name.contains(&typed)
                .then(|| (!name.starts_with(&typed), name, value))
        })
        .collect();
    matches.sort_unstable();
    let mut seen = BTreeSet::new();
    let values = matches
        .into_iter()
        .map(|(_, _, value)| value)
        .filter(|value| seen.insert(value.clone()))
        .collect();
    crate::mcp::completion::completion_info(values)
}

/// One line of a menu or catalog, short enough to scan.
fn short(description: &str) -> String {
    let line = description.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= MAX_ROW_DESCRIPTION {
        return line;
    }
    let cut: String = line.chars().take(MAX_ROW_DESCRIPTION).collect();
    let end = cut.rfind(' ').unwrap_or(cut.len());
    format!("{}…", &cut[..end])
}

/// A bulleted catalog within the prompt's byte budget.
fn catalog(rows: impl IntoIterator<Item = String>) -> String {
    let mut text = String::new();
    let mut left_out = 0usize;
    for row in rows {
        if left_out > 0 || text.len() + row.len() > MAX_CATALOG_BYTES {
            left_out += 1;
            continue;
        }
        text.push_str("- ");
        text.push_str(&row);
        text.push('\n');
    }
    if left_out > 0 {
        text.push_str(&format!("- …and {left_out} more that did not fit here.\n"));
    }
    text
}

#[cfg(all(test, feature = "gateway"))]
mod tests;
